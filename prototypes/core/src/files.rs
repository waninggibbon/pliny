use std::fs::{self, Permissions};
use std::io::{self, Write};
use std::path::Path;

/// Replaces `target` in one step: writes a temporary file in the same folder, flushes it to disk,
/// then renames it. `target` must not be a symlink, since the rename would replace the link.
pub(crate) fn write_atomic(
    target: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
) -> io::Result<()> {
    let folder = target
        .parent()
        .ok_or_else(|| io::Error::other("path has no parent folder"))?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".pliny-save-").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The system umask still applies, so a new file gets the usual permissions.
        builder.permissions(Permissions::from_mode(0o666));
    }
    let mut temp = builder.tempfile_in(folder)?;
    temp.write_all(bytes)?;
    if let Some(permissions) = permissions {
        temp.as_file().set_permissions(permissions)?;
    }
    temp.as_file().sync_all()?;
    temp.persist(target).map_err(|e| e.error)?;
    // Makes the rename itself survive a power cut. The data is already safe, so ignore failure.
    if let Ok(folder) = fs::File::open(folder) {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// Reads a file, or returns `None` if it doesn't exist.
pub(crate) fn read_if_present(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
