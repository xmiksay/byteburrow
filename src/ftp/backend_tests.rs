use super::*;

#[test]
fn write_errors_map_to_ftp_replies() {
    let io = |k: io::ErrorKind| WriteError::Io(io::Error::from(k));
    assert_eq!(write_err(io(io::ErrorKind::AlreadyExists)).code, 550);
    assert_eq!(write_err(io(io::ErrorKind::FileTooLarge)).code, 552);
    assert_eq!(write_err(io(io::ErrorKind::InvalidInput)).code, 550);
    assert_eq!(write_err(io(io::ErrorKind::PermissionDenied)).code, 550);
    assert_eq!(write_err(io(io::ErrorKind::ConnectionReset)).code, 426);
    assert_eq!(write_err(io(io::ErrorKind::TimedOut)).code, 426, "stalled");
    let moved = io::Error::new(io::ErrorKind::ResourceBusy, crate::storage::StorageMoved);
    assert_eq!(write_err(WriteError::Io(moved)).code, 450);
    assert_eq!(
        write_err(io(io::ErrorKind::ResourceBusy)).code,
        451,
        "a genuine EBUSY is no moved storage"
    );
    assert_eq!(
        write_err(WriteError::Db(sea_orm::DbErr::Custom("x".into()))).code,
        451
    );
}

#[test]
fn read_errors_map_to_ftp_replies() {
    assert_eq!(io_err(&io::ErrorKind::NotFound.into()).code, 550);
    assert_eq!(io_err(&io::ErrorKind::NotADirectory.into()).code, 550);
    assert_eq!(io_err(&io::ErrorKind::Other.into()).code, 451);
}
