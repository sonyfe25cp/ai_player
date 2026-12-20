//! Current-user Windows DPAPI storage for the complete model configuration.
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::Path,
};
use windows::{
    Win32::{
        Foundation::HLOCAL,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    },
    core::{GUID, Owned, PCWSTR},
};

// Bound allocations even if a damaged or unrelated file replaces models.dat.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result.context("无法打开本机模型配置")?,
    };
    let mut ciphertext = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut ciphertext)
        .context("读取本机模型配置失败")?;
    ensure!(
        (1..=MAX_FILE_BYTES).contains(&ciphertext.len()),
        "本机模型配置文件大小异常"
    );
    dpapi(&ciphertext, false)
        .map(Some)
        .context("模型配置已损坏或当前 Windows 用户无法解密")
}

pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(
        (1..=MAX_FILE_BYTES).contains(&bytes.len()),
        "本机模型配置大小异常"
    );
    let encrypted = dpapi(bytes, true).context("Windows 无法加密模型配置")?;
    ensure!(encrypted.len() <= MAX_FILE_BYTES, "加密后的模型配置过大");
    fs::create_dir_all(path.parent().context("无效的模型配置目录")?)?;
    let temp = path.with_extension(format!("{:?}.tmp", GUID::new()?));
    let mut file = File::create_new(&temp).context("无法创建加密模型配置")?;
    let saved = file.write_all(&encrypted).and_then(|()| file.sync_all());
    drop(file);
    // Rename on the same volume replaces the destination in one operation.
    // Never delete the previous configuration in an attempt to force a save.
    if let Err(error) = saved.and_then(|()| fs::rename(&temp, path)) {
        let _ = fs::remove_file(&temp);
        return Err(error).context("无法保存加密模型配置，原配置未更改");
    }
    Ok(())
}

pub(super) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result.context("无法删除本机模型配置"),
    }
}

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI only reads the input during the call. Omitting LOCAL_MACHINE
    // binds protection to this user. The returned bytes belong to LocalFree.
    unsafe {
        let flags = CRYPTPROTECT_UI_FORBIDDEN;
        if protect {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, flags, &mut output)?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, flags, &mut output)?;
        }
        let _memory = Owned::new(HLOCAL(output.pbData.cast()));
        ensure!(
            !output.pbData.is_null() && output.cbData > 0,
            "Windows 返回了空的模型配置"
        );
        let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let bytes = buffer.to_vec();
        if !protect {
            // Clear the extra plaintext copy before releasing DPAPI's buffer.
            for byte in buffer {
                std::ptr::write_volatile(byte, 0);
            }
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn encrypted_file_round_trips_replaces_and_deletes() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("xideng-models-{:?}", GUID::new()?));
        let path = dir.join("models.dat");
        let first = b"synthetic credential for a local storage test";
        let second = b"replacement configuration";
        assert!(read(&path)?.is_none());
        write(&path, first)?;
        let stored = fs::read(&path)?;
        assert!(!stored.windows(first.len()).any(|w| w == first));
        assert!(read(&path)?.as_deref() == Some(first.as_slice()));
        write(&path, second)?;
        assert!(read(&path)?.as_deref() == Some(second.as_slice()));
        // Deny sharing to exercise a failed replacement after the temporary
        // ciphertext was written. The previous file must still be readable.
        let locked = File::options().read(true).share_mode(0).open(&path)?;
        assert!(write(&path, first).is_err());
        drop(locked);
        assert!(read(&path)?.as_deref() == Some(second.as_slice()));
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        remove(&path)?;
        remove(&path)?;
        assert!(read(&path)?.is_none());
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn corrupted_or_empty_files_are_not_missing_configurations() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("xideng-models-{:?}", GUID::new()?));
        let path = dir.join("models.dat");
        write(&path, b"temporary test fixture")?;
        let stored = fs::read(&path)?;
        for truncated in [&stored[..stored.len() / 2], &stored[..0]] {
            fs::write(&path, truncated)?;
            assert!(read(&path).is_err());
            assert!(fs::read(&path)? == truncated);
        }
        remove(&path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
