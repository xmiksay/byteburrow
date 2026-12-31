use super::*;

#[test]
fn write_errors_map_to_ftp_replies() {
    let io = |k: io::ErrorKind| WriteError::Io(io::Error::from(k));
    assert_eq!(
        write_err(io(io::ErrorKind::AlreadyExists)).kind(),
        ErrorKind::PermanentFileNotAvailable
    );
    assert_eq!(
        write_err(io(io::ErrorKind::FileTooLarge)).kind(),
        ErrorKind::ExceededStorageAllocationError
    );
    assert_eq!(
        write_err(io(io::ErrorKind::InvalidInput)).kind(),
        ErrorKind::PermissionDenied
    );
    let moved = io::Error::new(io::ErrorKind::ResourceBusy, crate::storage::StorageMoved);
    assert_eq!(
        write_err(WriteError::Io(moved)).kind(),
        ErrorKind::TransientFileNotAvailable
    );
    assert_ne!(
        write_err(io(io::ErrorKind::ResourceBusy)).kind(),
        ErrorKind::TransientFileNotAvailable,
        "a genuine EBUSY is no moved storage"
    );
    assert_eq!(
        write_err(WriteError::Db(sea_orm::DbErr::Custom("x".into()))).kind(),
        ErrorKind::LocalError
    );
}

#[test]
fn metadata_reports_plain_files_and_directories() {
    let now = SystemTime::now();
    let file = DropMeta {
        len: 3,
        dir: false,
        modified: now,
    };
    assert!(file.is_file() && !file.is_dir() && !file.is_symlink());
    assert_eq!(file.len(), 3);
    assert_eq!(file.modified().expect("mtime"), now);
}
