use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const FLAG_PUT: u8 = 0;
const FLAG_DEL: u8 = 1;
const HEADER_SIZE: usize = 13; // 4 crc + 4 key_len + 4 val_len + 1 flag

// standard ieee 802.3 crc32 table generated at compile time
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        let idx = ((crc ^ (b as u32)) & 0xff) as usize;
        crc = (crc >> 8) ^ CRC_TABLE[idx];
    }
    !crc
}

fn encode_record(flag: u8, key: &[u8], val: &[u8]) -> Vec<u8> {
    let key_len = key.len() as u32;
    let val_len = val.len() as u32;

    let mut payload = Vec::with_capacity(9 + key.len() + val.len());
    payload.extend_from_slice(&key_len.to_le_bytes());
    payload.extend_from_slice(&val_len.to_le_bytes());
    payload.push(flag);
    payload.extend_from_slice(key);
    payload.extend_from_slice(val);

    let checksum = crc32(&payload);

    let mut record = Vec::with_capacity(4 + payload.len());
    record.extend_from_slice(&checksum.to_le_bytes());
    record.extend_from_slice(&payload);
    record
}

struct KvStore {
    path: PathBuf,
    file: File,
    index: HashMap<Vec<u8>, u64>,
    offset: u64,
}

impl KvStore {
    fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)?;

        let (index, valid_offset) = Self::recover(&mut file)?;
        file.seek(SeekFrom::Start(valid_offset))?;

        Ok(Self {
            path,
            file,
            index,
            offset: valid_offset,
        })
    }

    fn recover(file: &mut File) -> io::Result<(HashMap<Vec<u8>, u64>, u64)> {
        let file_len = file.metadata()?.len();
        file.seek(SeekFrom::Start(0))?;

        let mut index = HashMap::new();
        let mut pos: u64 = 0;

        loop {
            if pos == file_len {
                break;
            }
            // torn header at tail
            if file_len - pos < HEADER_SIZE as u64 {
                break;
            }

            let mut header = [0u8; HEADER_SIZE];
            if file.read_exact(&mut header).is_err() {
                break;
            }

            let expected_crc = u32::from_le_bytes(header[0..4].try_into().unwrap());
            let key_len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            let val_len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
            let flag = header[12];

            let body_len = match key_len.checked_add(val_len) {
                Some(n) => n as u64,
                None => break,
            };

            // torn body at tail
            if file_len - pos - (HEADER_SIZE as u64) < body_len {
                break;
            }

            let mut body = vec![0u8; body_len as usize];
            if file.read_exact(&mut body).is_err() {
                break;
            }

            // verify checksum over everything after the first 4 bytes
            let mut check_buf = Vec::with_capacity(9 + body.len());
            check_buf.extend_from_slice(&header[4..13]);
            check_buf.extend_from_slice(&body);

            if crc32(&check_buf) != expected_crc {
                break;
            }

            let key = body[..key_len].to_vec();
            match flag {
                FLAG_PUT => {
                    index.insert(key, pos);
                }
                FLAG_DEL => {
                    index.remove(&key);
                }
                _ => break,
            }

            pos += HEADER_SIZE as u64 + body_len;
        }

        // drop any corrupted or half-written tail
        if pos < file_len {
            file.set_len(pos)?;
            file.sync_data()?;
        }

        Ok((index, pos))
    }

    fn set(&mut self, key: &[u8], val: &[u8], sync: bool) -> io::Result<()> {
        let record = encode_record(FLAG_PUT, key, val);
        let record_offset = self.offset;

        self.file.seek(SeekFrom::Start(record_offset))?;
        self.file.write_all(&record)?;
        if sync {
            self.file.sync_data()?;
        }

        self.index.insert(key.to_vec(), record_offset);
        self.offset += record.len() as u64;
        Ok(())
    }

    fn get(&mut self, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        let Some(&record_offset) = self.index.get(key) else {
            return Ok(None);
        };

        self.file.seek(SeekFrom::Start(record_offset))?;
        let mut header = [0u8; HEADER_SIZE];
        self.file.read_exact(&mut header)?;

        let key_len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let val_len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;

        self.file.seek(SeekFrom::Current(key_len as i64))?;
        let mut val = vec![0u8; val_len];
        self.file.read_exact(&mut val)?;

        // restore write cursor to end of log
        self.file.seek(SeekFrom::Start(self.offset))?;
        Ok(Some(val))
    }

    fn delete(&mut self, key: &[u8], sync: bool) -> io::Result<()> {
        if !self.index.contains_key(key) {
            return Ok(());
        }

        let record = encode_record(FLAG_DEL, key, &[]);
        self.file.seek(SeekFrom::Start(self.offset))?;
        self.file.write_all(&record)?;
        if sync {
            self.file.sync_data()?;
        }

        self.index.remove(key);
        self.offset += record.len() as u64;
        Ok(())
    }

    fn compact(&mut self) -> io::Result<()> {
        let tmp_path = self.path.with_extension("db.compact");
        let mut tmp_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp_path)?;

        let mut new_index = HashMap::with_capacity(self.index.len());
        let mut new_offset: u64 = 0;

        // collect keys so we don't borrow self.index while calling self.get
        let keys: Vec<Vec<u8>> = self.index.keys().cloned().collect();
        for key in keys {
            if let Some(val) = self.get(&key)? {
                let record = encode_record(FLAG_PUT, &key, &val);
                tmp_file.write_all(&record)?;
                new_index.insert(key, new_offset);
                new_offset += record.len() as u64;
            }
        }

        // make sure new file is on disk before replacing old one
        tmp_file.sync_all()?;
        drop(tmp_file);

        fs::rename(&tmp_path, &self.path)?;

        // fsync parent directory so the rename itself is durable
        if let Some(parent) = self.path.parent() {
            let dir_path = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            if let Ok(dir) = File::open(dir_path) {
                let _ = dir.sync_all();
            }
        }

        self.file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)?;
        self.file.seek(SeekFrom::Start(new_offset))?;
        self.index = new_index;
        self.offset = new_offset;
        Ok(())
    }
}

fn run_bench(db_path: &Path) -> io::Result<()> {
    let total = 10_000usize;

    // 1. fsync every write
    let _ = fs::remove_file(db_path);
    let mut store = KvStore::open(db_path)?;
    let start = Instant::now();
    for i in 0..total {
        let k = format!("key_{i}");
        let v = format!("value_{i}_payload_data");
        store.set(k.as_bytes(), v.as_bytes(), true)?;
    }
    let sync_every_ms = start.elapsed().as_millis();

    // 2. fsync once per 100 writes
    let _ = fs::remove_file(db_path);
    let mut store = KvStore::open(db_path)?;
    let start = Instant::now();
    for i in 0..total {
        let k = format!("key_{i}");
        let v = format!("value_{i}_payload_data");
        let do_sync = (i + 1) % 100 == 0;
        store.set(k.as_bytes(), v.as_bytes(), do_sync)?;
    }
    let sync_batch_ms = start.elapsed().as_millis();

    let _ = fs::remove_file(db_path);
    println!("10,000 writes (fsync every write):  {} ms", sync_every_ms);
    println!("10,000 writes (fsync per 100 writes): {} ms", sync_batch_ms);
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    let db_path = PathBuf::from(args.get(1).map(|s| s.as_str()).unwrap_or("data.db"));

    if args.get(2).map(|s| s.as_str()) == Some("bench") {
        return run_bench(&db_path);
    }

    let mut store = KvStore::open(&db_path)?;
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = line?;
        let parts: Vec<&str> = line.trim().splitn(3, ' ').collect();
        if parts.is_empty() || parts[0].is_empty() {
            continue;
        }

        match parts[0] {
            "set" if parts.len() == 3 => {
                store.set(parts[1].as_bytes(), parts[2].as_bytes(), true)?;
                writeln!(stdout, "ok")?;
            }
            "get" if parts.len() >= 2 => match store.get(parts[1].as_bytes())? {
                Some(val) => writeln!(stdout, "{}", String::from_utf8_lossy(&val))?,
                None => writeln!(stdout, "(nil)")?,
            },
            "delete" if parts.len() >= 2 => {
                store.delete(parts[1].as_bytes(), true)?;
                writeln!(stdout, "ok")?;
            }
            "compact" => {
                store.compact()?;
                writeln!(stdout, "ok")?;
            }
            "exit" | "quit" => break,
            _ => writeln!(stdout, "err: expected set <k> <v> | get <k> | delete <k> | compact")?,
        }
        stdout.flush()?;
    }

    Ok(())
}