use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_db(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("tinykv_{name}_{nanos}.db"))
}

fn run_cmds(db: &PathBuf, input: &str) -> String {
    let bin = env!("CARGO_BIN_EXE_tinykv");
    let mut child = Command::new(bin)
        .arg(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("failed to spawn tinykv");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn put_get_delete_and_reopen() {
    let db = temp_db("basic");
    let out = run_cmds(
        &db,
        "set user bala\nset city vijayawada\nget user\ndelete city\nget city\nexit\n",
    );
    assert_eq!(out, "ok\nok\nbala\nok\n(nil)\n");

    // reopen existing db and verify persistence
    let out2 = run_cmds(&db, "get user\nget city\nexit\n");
    assert_eq!(out2, "bala\n(nil)\n");

    let _ = fs::remove_file(&db);
}

#[test]
fn recovers_from_torn_tail_and_bitflip() {
    let db = temp_db("corrupt");
    run_cmds(&db, "set k1 v1\nset k2 v2\nexit\n");

    // append torn half-record
    let mut f = OpenOptions::new().append(true).open(&db).unwrap();
    f.write_all(&[0xaa, 0xbb, 0xcc, 0xdd, 0x04, 0x00]).unwrap();
    drop(f);

    let out = run_cmds(&db, "get k1\nget k2\nset k3 v3\nexit\n");
    assert_eq!(out, "v1\nv2\nok\n");

    // flip one byte inside the last record (k3)
    let mut f = OpenOptions::new().read(true).write(true).open(&db).unwrap();
    let len = f.metadata().unwrap().len();
    f.seek(SeekFrom::Start(len - 1)).unwrap();
    let mut last = [0u8; 1];
    f.read_exact(&mut last).unwrap();
    last[0] ^= 0xff;
    f.seek(SeekFrom::Start(len - 1)).unwrap();
    f.write_all(&last).unwrap();
    drop(f);

    // k1 and k2 survive, corrupted k3 is dropped
    let out2 = run_cmds(&db, "get k1\nget k2\nget k3\nexit\n");
    assert_eq!(out2, "v1\nv2\n(nil)\n");

    let _ = fs::remove_file(&db);
}

#[test]
fn compact_reclaims_space_and_keeps_latest_values() {
    let db = temp_db("compact");
    let mut cmds = String::new();
    for i in 0..100 {
        cmds.push_str(&format!("set hot_key value_version_{i}\n"));
    }
    cmds.push_str("set keep_me alive\nexit\n");
    run_cmds(&db, &cmds);

    let before_size = fs::metadata(&db).unwrap().len();
    let out = run_cmds(&db, "compact\nget hot_key\nget keep_me\nexit\n");
    let after_size = fs::metadata(&db).unwrap().len();

    assert_eq!(out, "ok\nvalue_version_99\nalive\n");
    assert!(after_size < before_size);

    let _ = fs::remove_file(&db);
}