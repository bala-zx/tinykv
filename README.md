# tinykv

an append-only key-value store in rust that survives sudden process kills and torn writes.

## why it exists

writing to a file does not mean the bytes are on disk—the kernel holds them in the page cache until `fsync` runs. if power cuts mid-write, the file ends up with a half-written record at the end. tinykv frames every entry with a crc32 checksum, only returns `ok` after `fsync`, and truncates broken tail records on startup.

## build and run

```bash
cargo build --release

# run unit & recovery tests
cargo test

# interactive cli
./target/release/tinykv data.db
set name bala
get name
compact
exit

# benchmark fsync cost
./target/release/tinykv bench.db bench

# randomized crash and torn-write stress test
python crash_test.py
```

## how it works

every write appends a binary record to a single log file:

```text
+----------+----------+----------+------+---------+-----------+
| crc32 4B | k_len 4B | v_len 4B | flag |   key   |   value   |
+----------+----------+----------+------+---------+-----------+
```

* **writes:** build the record, append to the log, call `sync_data()`, then update the in-memory `HashMap<key, file_offset>`.
* **reads:** look up the offset in memory, `seek` directly to that byte in the file, and read the value.
* **recovery:** on startup, scan from byte 0. if the file ends mid-header, mid-body, or fails the crc32 check, truncate the file back to the last valid offset.
* **compaction:** write only live keys to a temporary file, call `sync_all()`, atomically `rename` over the old log, and `fsync` the parent directory.

## results

tested on amd ryzen 7 7730u / samsung mzvl4512hblu-00bh1 nvme ssd:

| workload | time | throughput |
| :--- | :--- | :--- |
| 10,000 writes (`fsync` every write) | 12,285 ms | 814 ops/sec |
| 10,000 writes (`fsync` per 100 writes) | 330 ms | 30,303 ops/sec |
| 200 rounds `kill -9` + torn tail recovery | pass | 0 lost keys |

## what went wrong

* initially forgot to `fsync` the parent directory after `rename` during compaction—without syncing the directory entry, a power cut right after rename can still point to the old inode.
* `kill -9` tests process crashes, not true power loss, because the os kernel still flushes the page cache. appending partial and corrupted bytes in `crash_test.py` is how i simulated torn disk sectors.

## limits and next steps

* the entire key index lives in ram, so keys cannot exceed available memory.
* single-threaded blocking i/o; next step would be group commit across concurrent writers.