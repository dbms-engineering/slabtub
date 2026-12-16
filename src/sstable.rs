use crate::Value;
use crate::bloom_filter::{BloomFilter, hash};
use crate::codec::{Decoder, put_64, put_bytes, put_entry};
use crate::error::{Result, corruption};
use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

const BLOCK_SIZE: u16 = 4096;
const BLOOM_BITS_PER_KEY: u8 = 10;
const FOOTER_SIZE: u8 = 40;
const MAGIC: u64 = u64::from_le_bytes(*b"SLAB_TUB");

pub struct TableBuilder {
    out: BufWriter<File>,
    offset: u64,
    block: Vec<u8>,
    last_key: Vec<u8>,
    index: Vec<u8>,
    hashes: Vec<u64>,
    entries: u64,
}

struct BlockHandle {
    last_key: Vec<u8>,
    offset: u64,
    len: u64,
}

pub struct Table {
    file: File,
    size: u64,
    index: Vec<BlockHandle>,
    bloom: BloomFilter,
}

pub struct TableIter<'a> {
    table: &'a Table,
    next_block: usize,
    entries: std::vec::IntoIter<(Vec<u8>, Value)>,
    start: Vec<u8>,
    done: bool,
}

fn read_chunk(file: &File, file_size: u64, offset: u64, len: u64) -> Result<Vec<u8>> {
    let in_bounds = offset.checked_add(len).is_some_and(|end| end <= file_size);
    if len < 4 || !in_bounds {
        return Err(corruption(format!(
            "length at {offset} (len{len}) is outside the file "
        )));
    }
    let mut buf = vec![0u8; len as usize];
    file.read_exact_at(&mut buf, offset)?;
    let body_len = buf.len() - 4;
    let stored = u32::from_le_bytes(buf[body_len..].try_into().unwrap());
    buf.truncate(body_len);

    if crc32fast::hash(&buf) != stored {
        return Err(corruption(format!(
            "checksum mismatch in the block at offset {offset}"
        )));
    }
    Ok(buf)
}

impl TableBuilder {
    pub fn create(path: &Path) -> Result<Self> {
        let file = File::options().write(true).create_new(true).open(path)?;
        Ok(TableBuilder {
            out: BufWriter::new(file),
            offset: 0,
            block: Vec::with_capacity(BLOCK_SIZE as usize * 2),
            last_key: Vec::new(),
            index: Vec::new(),
            hashes: Vec::new(),
            entries: 0,
        })
    }

    // keys must be added in strictly increasing order
    pub fn add(&mut self, key: &[u8], value: &Value) -> Result<()> {
        if self.entries > 0 && key < self.last_key.as_slice() {
            return Err(corruption(
                "keys must be added in strictly increasing order",
            ));
        }
        put_entry(&mut self.block, key, value);
        self.hashes.push(hash(key));
        self.last_key.clear();
        self.last_key.extend_from_slice(key);
        self.entries += 1;
        Ok(())
    }

    pub fn write_chunk(&mut self, data: &[u8]) -> Result<(u64, u64)> {
        self.out.write_all(data)?;
        self.out.write_all(&crc32fast::hash(data).to_le_bytes());
        let offset = self.offset;
        let len = data.len() as u64 + 4;
        Ok((offset, len))
    }

    pub fn finish_block(&mut self) -> Result<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        let block = std::mem::take(&mut self.block);
        let (offset, len) = self.write_chunk(&block)?;
        put_bytes(&mut self.index, &self.last_key);
        put_64(&mut self.index, offset);
        put_64(&mut self.index, len);
        self.block = block;
        self.block.clear();
        Ok(())
    }

    pub fn finish(mut self) -> Result<u64> {
        self.finish_block()?;
        let mut filter = Vec::new();
        BloomFilter::build(&self.hashes, BLOOM_BITS_PER_KEY).encode(&mut filter);
        let (bloom_offset, bloom_len) = self.write_chunk(&filter)?;
        let index = std::mem::take(&mut self.index);
        let (index_offset, index_len) = self.write_chunk(&index)?;
        let mut footer = Vec::with_capacity(FOOTER_SIZE as usize);

        for v in [
            MAGIC,
            bloom_offset,
            bloom_len,
            index_offset,
            index_len,
            self.entries,
        ] {
            put_64(&mut footer, v);
        }

        self.out.write_all(&footer)?;
        let file = self.out.into_inner().map_err(|f| f.into_error())?;
        file.sync_all()?;

        Ok(self.entries)
    }
}

impl Table {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        if size < FOOTER_SIZE as u64 {
            return Err(corruption("File too small to be a valid sstable"));
        }
        let mut footer = [0u8; FOOTER_SIZE as usize];
        file.read_exact_at(&mut footer, size - FOOTER_SIZE as u64)?;
        let mut d = Decoder::new(&footer);
        let (bloom_offset, bloom_len) = (d.u64()?, d.u64()?);
        let (index_offset, index_len) = (d.u64()?, d.u64()?);
        // let entries= d.u64();
        if d.u64()? != MAGIC {
            return Err(corruption("bad magic number: not slab_tub Table"));
        }

        let bloom = BloomFilter::decode(&read_chunk(&file, size, bloom_offset, bloom_len)?)?;
        let index_data = read_chunk(&file, size, index_offset, index_len)?;
        let mut index = Vec::new();
        let mut d = Decoder::new(&index_data);

        while !d.is_empty() {
            index.push(BlockHandle {
                last_key: d.bytes()?.to_vec(),
                offset: d.u64()?,
                len: d.u64()?,
            });
        }
        Ok(Table {
            file,
            size,
            index,
            bloom,
        })
    }

    fn read_block(&self, h: &BlockHandle) -> Result<Vec<u8>> {
        read_chunk(&self.file, self.size, h.offset, h.len)
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Value>> {
        if !self.bloom.may_contain(hash(key)) {
            return Ok(None);
        };

        let i = self.index.partition_point(|h| h.last_key.as_slice() < key);

        let Some(handle) = self.index.get(i) else {
            return Ok(None);
        };

        let block = self.read_block(handle)?;
        let mut d = Decoder::new(&block);

        while !d.is_empty() {
            let (k, v) = d.entry()?;
            match k.cmp(key) {
                Ordering::Less => continue,
                Ordering::Equal => return Ok(Some(v.to_value())),
                Ordering::Greater => break,
            }
        }
        Ok(None)
    }

    pub fn iter_from(&self, start: &[u8]) -> TableIter<'_> {
        TableIter {
            table: self,
            next_block: self
                .index
                .partition_point(|h| h.last_key.as_slice() < start),
            entries: Vec::new().into_iter(),
            start: start.to_vec(),
            done: false,
        }
    }
}

impl TableIter<'_> {
    fn load_next_block(&mut self) -> Result<bool> {
        let Some(h) = self.table.index.get(self.next_block) else {
            return Ok(false);
        };
        self.next_block += 1;
        let block = self.table.read_block(h)?;
        let mut d = Decoder::new(&block);
        let mut out = Vec::new();
        while !d.is_empty() {
            let (k, v) = d.entry()?;
            if k >= self.start.as_slice() {
                out.push((k.to_vec(), v.to_value()));
            }
        }
        self.entries = out.into_iter();
        Ok(true)
    }
}

impl Iterator for TableIter<'_> {
    type Item = Result<(Vec<u8>, Value)>;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(e) = self.entries.next() {
            return Some(Ok(e));
        }
        match self.load_next_block() {
            Ok(true) => {}
            Ok(false) => self.done = true,
            Err(e) => {
                self.done = true;
                return Some(Err(e));
            }
        }
        None
    }
}
