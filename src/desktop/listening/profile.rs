//! A single, current-Windows-user voiceprint. Only encrypted bytes reach disk.
use crate::desktop::{
    settings_path,
    speaker_model::{DIM, MODEL_ID},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    pub embedding: Vec<f32>,
    pub enabled: bool,
    pub strict: bool,
}

impl Profile {
    fn validate(&self) -> Result<()> {
        let norm_sq: f32 = self.embedding.iter().map(|x| x * x).sum();
        ensure!(
            self.embedding.len() == DIM && (norm_sq - 1.).abs() < 0.001,
            "声纹数据无效，请重新录入"
        );
        Ok(())
    }
}

fn path() -> Result<PathBuf> {
    Ok(settings_path()
        .context("无法定位本地声纹目录")?
        .with_file_name("speaker.dat"))
}

pub fn load() -> Result<Option<Profile>> {
    load_at(&path()?)
}

pub fn save(profile: &Profile) -> Result<()> {
    save_at(&path()?, profile).context("保存本地声纹失败")
}

pub fn delete() -> Result<()> {
    delete_at(&path()?).context("删除本地声纹失败")
}

fn load_at(path: &Path) -> Result<Option<Profile>> {
    let file = match File::open(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result.context("无法打开本地声纹")?,
    };
    const LIMIT: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .context("读取本地声纹失败")?;
    ensure!(
        (1..=LIMIT).contains(&(bytes.len() as u64)),
        "本地声纹文件大小异常"
    );
    let plain = dpapi(bytes, false).context("当前 Windows 用户无法解密本地声纹")?;
    let (model, profile): (&str, Profile) =
        serde_json::from_slice(&plain).context("本地声纹数据已损坏")?;
    ensure!(model == MODEL_ID, "声纹模型已更换，请重新录入");
    profile.validate()?;
    Ok(Some(profile))
}

fn save_at(path: &Path, profile: &Profile) -> Result<()> {
    profile.validate()?;
    let bytes = dpapi(serde_json::to_vec(&(MODEL_ID, profile))?, true)?;
    fs::create_dir_all(path.parent().context("无效的声纹目录")?)?;
    // Same-directory rename replaces the old profile without a gap on failure.
    let temp = path.with_extension(format!("{:?}.tmp", GUID::new()?));
    let mut file = File::create_new(&temp)?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|()| fs::rename(&temp, path)) {
        let _ = fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

fn delete_at(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn dpapi(mut data: Vec<u8>, protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let flags = CRYPTPROTECT_UI_FORBIDDEN; // No machine-wide sharing.
    // DPAPI borrows input for this call and returns a LocalFree-owned buffer.
    unsafe {
        if protect {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, flags, &mut output)?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, flags, &mut output)?;
        }
        let _memory = Owned::new(HLOCAL(output.pbData.cast()));
        ensure!(
            !output.pbData.is_null() && output.cbData > 0,
            "Windows 返回了空声纹数据"
        );
        Ok(std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Profile {
        let mut embedding = vec![0.; DIM];
        embedding[0] = 1.;
        Profile {
            embedding,
            enabled: true,
            strict: false,
        }
    }

    #[test]
    fn encrypted_protection_settings_survive_replacement_and_deletion() -> Result<()> {
        let path = std::env::temp_dir().join(format!("xideng-{:?}.dat", GUID::new()?));
        assert!(load_at(&path)?.is_none());
        let mut profile = sample();
        save_at(&path, &profile)?;
        assert!(serde_json::from_slice::<serde_json::Value>(&fs::read(&path)?).is_err());
        assert!(load_at(&path)?.unwrap().enabled);
        profile.enabled = false;
        profile.strict = true;
        save_at(&path, &profile)?;
        let saved = load_at(&path)?.unwrap();
        assert!(!saved.enabled && saved.strict && saved.embedding == profile.embedding);
        profile.embedding[0] = f32::NAN;
        assert!(save_at(&path, &profile).is_err());
        assert!(load_at(&path)?.unwrap().strict);
        delete_at(&path)?;
        assert!(load_at(&path)?.is_none());
        Ok(())
    }

    #[test]
    fn corrupt_or_incompatible_profiles_are_never_treated_as_absent() -> Result<()> {
        let path = std::env::temp_dir().join(format!("xideng-{:?}.dat", GUID::new()?));
        fs::write(&path, b"broken")?;
        assert!(load_at(&path).is_err());
        let mut profile = sample();
        for model in ["other-model", MODEL_ID] {
            if model == MODEL_ID {
                profile.embedding.pop();
            }
            fs::write(&path, dpapi(serde_json::to_vec(&(model, &profile))?, true)?)?;
            assert!(load_at(&path).is_err());
        }
        delete_at(&path)?;
        Ok(())
    }
}
