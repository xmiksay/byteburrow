use std::io::{Read, Seek, SeekFrom};

use super::read_at;
use byteburrow_worker::media::{BUDGET, RangeReader};

fn temp_file(name: &str) -> (std::path::PathBuf, std::fs::File) {
    let path = crate::test_support::scratch_dir(&format!("bb_{name}")).join("file");
    let file = std::fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .expect("create");
    (path, file)
}

#[test]
fn a_local_file_is_read_by_ranges() {
    let (path, mut file) = temp_file("am_reader");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::io::Write::write_all(&mut file, &data).expect("write");
    let mut r = RangeReader::new(data.len() as u64, read_at(file));
    r.seek(SeekFrom::End(-5)).expect("seek");
    let mut tail = Vec::new();
    r.read_to_end(&mut tail).expect("read");
    assert_eq!(tail, data[data.len() - 5..]);
    r.rewind().expect("rewind");
    let mut all = Vec::new();
    r.read_to_end(&mut all).expect("read");
    assert_eq!(all, data);
    let _ = std::fs::remove_dir_all(path.parent().expect("scratch dir"));
}

#[test]
fn a_local_file_read_stops_at_the_budget() {
    let (path, file) = temp_file("am_budget");
    // Sparse: no bytes stored, only the length.
    let size = BUDGET + 1024 * 1024;
    file.set_len(size).expect("grow");
    let mut r = RangeReader::new(size, read_at(file));
    let err = std::io::copy(&mut r, &mut std::io::sink()).expect_err("over budget");
    assert!(err.to_string().contains("budget"), "{err}");
    let _ = std::fs::remove_dir_all(path.parent().expect("scratch dir"));
}
