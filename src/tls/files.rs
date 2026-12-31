//! Certificate storage is flat. Imported pairs are immutable so previous revisions
//! point at their original files even after rotation.
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use uuid::Uuid;

use crate::model::Certificate;

pub(super) const MAX_CHAIN: usize = 1024 * 1024;
pub(super) const MAX_KEY: usize = 64 * 1024;

fn check_root(root: &Path) -> Result<()> {
    let dir = fs::symlink_metadata(root).context("证书目录不可访问")?;
    ensure!(dir.is_dir(), "证书根路径必须是普通目录");
    Ok(())
}

pub(super) fn read(root: &Path, file: &str, limit: usize) -> Result<Vec<u8>> {
    check_root(root)?;
    ensure!(
        !file.is_empty()
            && file.len() <= 255
            && !file.starts_with('.')
            && file
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')),
        "证书及私钥只支持证书目录下的单个文件名"
    );
    let path = root.join(file);
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "证书材料必须是普通文件"
    );
    let handle = opts
        .open(path)
        .context("无法打开证书材料，请检查文件名和权限")?;
    let meta = handle.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "证书材料类型或大小无效"
    );
    let mut data = Vec::with_capacity(meta.len() as usize);
    handle.take((limit + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= limit, "证书材料超出大小限制");
    Ok(data)
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path).context("无法在证书目录创建新文件")?;
    if let Err(err) = file.write_all(data).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(path);
        return Err(err).context("证书写入失败");
    }
    Ok(())
}

pub(super) fn save(root: &Path, id: String, chain: &[u8], key: &[u8]) -> Result<Certificate> {
    check_root(root)?;
    let version = Uuid::new_v4().simple();
    let cert_file = format!("{version}.pem");
    let key_file = format!("{version}.key");
    let cert_path = root.join(&cert_file);
    let key_path = root.join(&key_file);
    write_new(&cert_path, chain)?;
    if let Err(err) = write_new(&key_path, key) {
        let _ = fs::remove_file(cert_path);
        return Err(err);
    }
    #[cfg(unix)]
    fs::File::open(root)?.sync_all()?;
    Ok(Certificate {
        id,
        cert_file,
        key_file,
    })
}
