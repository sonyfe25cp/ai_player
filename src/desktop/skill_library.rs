//! A skill is a reviewed copy, never a watched path. Loading cannot follow
//! references from an imported document or grant any game input authority.
use anyhow::{Context, Result, bail, ensure};
use azeroth_companion::game::skills::{CustomSkill, Selection};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const MAX_LIBRARY: usize = 4 * 1024 * 1024;
const MAX_COPIES: usize = 128;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    entries: Vec<CopyOnDisk>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyOnDisk {
    enabled: bool,
    source: String,
}

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub skill: CustomSkill,
    pub enabled: bool,
}

#[derive(Default)]
pub(super) struct Library {
    path: Option<PathBuf>,
    original: Option<Vec<u8>>,
    error: Option<String>,
    entries: Vec<Entry>,
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = vec![];
    file.take((MAX_LIBRARY + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_LIBRARY, "Skill 库文件过大");
    Ok(Some(bytes))
}

fn parse_entries(bytes: &[u8]) -> Result<Vec<Entry>> {
    let data: Saved = serde_json::from_slice(bytes).context("Skill 库文件格式无效")?;
    ensure!(data.version == 1, "不能识别此版本的 Skill 库");
    ensure!(
        data.entries.len() <= MAX_COPIES,
        "Skill 库超过 {MAX_COPIES} 份"
    );
    let mut entries: Vec<Entry> = vec![];
    for item in data.entries {
        let skill = CustomSkill::parse(&item.source)?;
        for existing in entries.iter().filter(|e| e.skill.target == skill.target) {
            ensure!(
                existing.skill.name != skill.name,
                "同一目标存在重名的 Skill"
            );
            ensure!(
                !item.enabled || !existing.enabled,
                "同一目标不能同时启用多个版本"
            );
        }
        entries.push(Entry {
            skill,
            enabled: item.enabled,
        });
    }
    Ok(entries)
}

impl Library {
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut library = Self {
            path,
            ..Default::default()
        };
        if let Err(error) = library.reload() {
            library.error = Some(format!("{error:#}"));
        }
        library
    }

    pub fn reload(&mut self) -> Result<()> {
        let path = self.path.as_ref().context("无法定位本机设置目录")?;
        let bytes = read(path)?;
        let entries = bytes
            .as_deref()
            .map(parse_entries)
            .transpose()?
            .unwrap_or_default();
        self.entries = entries;
        self.original = bytes;
        self.error = None;
        Ok(())
    }

    pub fn load_error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|e| e.enabled).count()
    }
    pub fn active(&self, target: &str) -> Option<&CustomSkill> {
        self.entries
            .iter()
            .find(|e| e.enabled && e.skill.target == target)
            .map(|e| &e.skill)
    }
    pub fn lookup(&self, target: &str, name: &str) -> Option<&CustomSkill> {
        self.entries
            .iter()
            .find(|e| e.skill.target == target && e.skill.name == name)
            .map(|e| &e.skill)
    }

    pub fn selection(&self) -> Selection {
        let mut selected = Selection::default();
        for e in self.entries.iter().filter(|e| e.enabled) {
            selected.insert(e.skill.clone());
        }
        selected
    }

    /// Serialize the copy seen in the preview, not a re-read of its source.
    /// In-memory state changes only after a successful same-directory replace.
    fn save(&mut self, entries: Vec<Entry>) -> Result<()> {
        ensure!(self.error.is_none(), "请先修复并重新读取 Skill 库");
        let path = self.path.as_ref().context("无法定位 Skill 库")?;
        let data = Saved {
            version: 1,
            entries: entries
                .iter()
                .map(|e| CopyOnDisk {
                    enabled: e.enabled,
                    source: e.skill.source(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&data)?;
        ensure!(bytes.len() <= MAX_LIBRARY, "Skill 库已达到大小上限");
        let checked = parse_entries(&bytes)?;
        fs::create_dir_all(path.parent().context("Skill 库路径无效")?)?;
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .context("无法创建 Skill 库临时文件")?;
        let result = (|| -> Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            ensure!(
                read(path)? == self.original,
                "Skill 库已在其他窗口修改，请重新读取后再试"
            );
            fs::rename(&temp, path).context("无法保存 Skill 库")?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result?;
        self.entries = checked;
        self.original = Some(bytes);
        Ok(())
    }

    pub fn import(&mut self, skill: CustomSkill) -> Result<()> {
        let mut entries = self.entries.clone();
        if let Some(entry) = entries
            .iter_mut()
            .find(|e| e.skill.target == skill.target && e.skill.name == skill.name)
        {
            if entry.skill == skill {
                return Ok(());
            }
            // Updating an active copy always requires a separate activation.
            *entry = Entry {
                skill,
                enabled: false,
            };
        } else {
            ensure!(
                entries.len() < MAX_COPIES,
                "本地库已满，请先移除不用的自定义版本"
            );
            entries.push(Entry {
                skill,
                enabled: false,
            });
        }
        self.save(entries)
    }

    pub fn select(&mut self, target: &str, name: Option<&str>) -> Result<()> {
        if let Some(name) = name
            && self.lookup(target, name).is_none()
        {
            bail!("找不到该版本，请重新选择");
        }
        let mut entries = self.entries.clone();
        for e in entries.iter_mut().filter(|e| e.skill.target == target) {
            e.enabled = name == Some(e.skill.name.as_str());
        }
        self.save(entries)
    }

    pub fn remove(&mut self, target: &str, name: &str) -> Result<()> {
        let mut entries = self.entries.clone();
        entries.retain(|e| e.skill.target != target || e.skill.name != name);
        ensure!(entries.len() != self.entries.len(), "该版本已不存在");
        self.save(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use azeroth_companion::game::skills::template;

    fn library(name: &str) -> (PathBuf, Library) {
        let path = std::env::temp_dir().join(format!("xideng-{}-{name}.json", std::process::id()));
        assert!(!path.exists());
        (path.clone(), Library::load(Some(path)))
    }
    fn make(target: &str, name: &str) -> CustomSkill {
        CustomSkill::parse(&template(target, name).unwrap()).unwrap()
    }

    #[test]
    fn versions_are_explicit_persistent_and_frozen_for_the_current_pilot() {
        let (path, mut lib) = library("versions");
        let id = "turn-in-quest";
        let mut doc = make(id, "first");
        let other = make("combat/mage", "first");
        for s in [doc.clone(), make(id, "second"), other.clone()] {
            lib.import(s).unwrap();
        }
        assert_eq!(lib.active_count(), 0);
        lib.select(id, Some("second")).unwrap();
        lib.select(id, Some("first")).unwrap();
        lib.select(&other.target, Some("first")).unwrap();
        let mut lib = Library::load(Some(path.clone()));
        assert_eq!(lib.active_count(), 2);
        assert_eq!(lib.active(id), Some(&doc));
        let frozen = lib.selection();
        lib.import(doc.clone()).unwrap();
        assert_eq!(lib.active(id), Some(&doc));
        doc.body = "更新后需要单独启用".into();
        lib.import(doc.clone()).unwrap();
        assert_eq!(lib.active(id), None);
        assert_ne!(frozen.get(id).unwrap().body, doc.body);
        assert_eq!(frozen.get(id).unwrap().name, "first");
        assert_eq!(lib.active("combat/mage"), Some(&other));
        lib.select(id, Some("first")).unwrap();
        assert_eq!(lib.active(id), Some(&doc));
        lib.remove(id, "first").unwrap();
        assert_eq!(lib.active(id), None);
        lib.select("combat/mage", None).unwrap();
        lib.reload().unwrap();
        assert_eq!(lib.active_count(), 0);
        assert_eq!(lib.entries().len(), 2);
        assert!(lib.select(id, Some("missing")).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn corrupt_or_concurrently_updated_library_is_not_overwritten() {
        let (path, mut first) = library("change");
        let mut second = Library::load(Some(path.clone()));
        let doc = make("navigate", "slow");
        first.import(doc.clone()).unwrap();
        assert!(second.import(make("navigate", "fast")).is_err());
        assert!(second.entries().is_empty());
        second.reload().unwrap();
        assert_eq!(second.entries()[0].skill, doc);
        fs::write(&path, b"invalid json").unwrap();
        let mut broken = Library::load(Some(path.clone()));
        assert!(broken.load_error().is_some());
        assert_eq!(broken.active_count(), 0);
        assert!(broken.import(doc).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"invalid json");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn loading_rejects_duplicate_and_conflicting_active_versions() {
        for (other, enabled) in [("first", false), ("second", true)] {
            let entries = [("first", true), (other, enabled)]
                .map(|(name, enabled)| CopyOnDisk {
                    enabled,
                    source: make("navigate", name).source(),
                })
                .into_iter()
                .collect();
            let bytes = serde_json::to_vec(&Saved {
                version: 1,
                entries,
            })
            .unwrap();
            assert!(parse_entries(&bytes).is_err());
        }
    }
}
