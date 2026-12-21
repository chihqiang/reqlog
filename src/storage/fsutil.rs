use std::fs;
use std::io::{self, Write};
use std::path::Path;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use tempfile::NamedTempFile;

/// 按需创建 `path`，并在 Unix 上将其限制为仅所有者可访问。
///
/// 目录模式为 `0700`；在非 Unix 平台上仅执行
/// 创建操作。
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// 在 Unix 上将现有文件限制为仅所有者可访问。
///
/// 在非 Unix 平台上此操作不执行任何操作。
pub fn restrict_private_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// 原子地用 `contents` 替换 `path`，并使用仅所有者可访问的文件权限。
///
/// 临时文件创建在目标目录中，因此最终重命名
/// 不会跨文件系统。在 Unix 上结果文件模式为 `0600`；在
/// 其他平台上目标文件的默认权限由平台决定。
pub fn write_private_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_private_atomic_with(path, |file| file.write_all(contents))
}

/// 通过 `write` 流式写入数据，原子地替换 `path`。
///
/// 临时文件与最终权限与 [`write_private_atomic`] 一致。
pub fn write_private_atomic_with<F>(path: &Path, write: F) -> io::Result<()>
where
    F: FnOnce(&mut fs::File) -> io::Result<()>,
{
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        )
    })?;
    let mut temp_file = NamedTempFile::new_in(parent)?;

    #[cfg(unix)]
    temp_file
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;

    write(temp_file.as_file_mut())?;
    temp_file.as_file().sync_all()?;
    temp_file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_round_trips_and_replaces() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("private.txt");

        write_private_atomic(&path, b"first").unwrap();
        write_private_atomic(&path, b"second").unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"second");
    }

    #[cfg(unix)]
    #[test]
    fn restricting_existing_file_tightens_mode() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("private.txt");
        fs::write(&path, b"content").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        restrict_private_file(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_and_directories_have_restricted_modes() {
        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("nested");
        let file = nested.join("secret");

        ensure_private_dir(&nested).unwrap();
        write_private_atomic(&file, b"secret").unwrap();

        let dir_mode = fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }
}
