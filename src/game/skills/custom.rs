//! User-selected strategies are plain text. Only the user-facing loader
//! resolves a path; guidance looks up a frozen copy by a built-in identifier.
use super::{Skill, Stage, builtin, combat, scene};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

pub const MAX_FILE_BYTES: usize = 16 * 1024;
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_DESCRIPTION_CHARS: usize = 160;
pub const MAX_SCENE_CHARS: usize = 1200;
pub const MAX_COMBAT_CHARS: usize = 600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CustomSkill {
    pub name: String,
    pub description: String,
    pub target: String,
    pub body: String,
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        (1..=MAX_NAME_CHARS).contains(&name.len())
            && !name.starts_with('-')
            && !name.ends_with('-')
            && !name.contains("--")
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "name 须为 1–{MAX_NAME_CHARS} 个小写英文字母或数字，词间可用单个短横线连接"
    );
    let numbered_device = name
        .strip_prefix("com")
        .or_else(|| name.strip_prefix("lpt"))
        .is_some_and(|s| matches!(s.as_bytes(), [b'1'..=b'9']));
    ensure!(
        !numbered_device && !matches!(name, "con" | "prn" | "aux" | "nul"),
        "name 不能使用 Windows 保留的设备名"
    );
    Ok(())
}

fn allowed_char(c: char) -> bool {
    c == '\n'
        || !(c.is_control()
            || matches!(c,
                '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' |
                '\u{2060}'..='\u{206f}' | '\u{feff}'
            ))
}

impl CustomSkill {
    /// A small, explicit header grammar shared by the desktop and CLI.
    /// There are no YAML includes, object tags, substitutions or directives.
    pub fn parse(source: &str) -> Result<Self> {
        ensure!(source.len() <= MAX_FILE_BYTES, "Skill 文件不能超过 16 KiB");
        let text = source
            .strip_prefix('\u{feff}')
            .unwrap_or(source)
            .replace("\r\n", "\n");
        ensure!(
            text.chars().all(allowed_char),
            "Skill 含制表符、控制字符或隐藏方向符，请清理后重试"
        );
        let (header, body) = text
            .strip_prefix("---\n")
            .context("首行应单独写 ---，随后填写 name、description 和 target")?
            .split_once("\n---\n")
            .context("请用独立一行 --- 结束文件头，换行后填写策略正文")?;
        let (mut name, mut description, mut target) = (None, None, None);
        for (i, line) in header.lines().enumerate() {
            let row = i + 2;
            let (key, value) = line
                .split_once(':')
                .with_context(|| format!("第 {row} 行应使用英文冒号分隔字段名与内容"))?;
            let slot = match key {
                "name" => &mut name,
                "description" => &mut description,
                "target" => &mut target,
                _ => bail!("第 {row} 行字段不支持，只能使用 name、description、target"),
            };
            ensure!(slot.is_none(), "第 {row} 行重复定义了 {key}");
            let value = value.trim();
            ensure!(!value.is_empty(), "第 {row} 行的 {key} 不能为空");
            *slot = Some(value);
        }
        let name = name.context("缺少 name 字段")?;
        validate_name(name)?;
        let description = description.context("缺少 description 字段")?;
        ensure!(
            description.chars().count() <= MAX_DESCRIPTION_CHARS,
            "description 不能超过 {MAX_DESCRIPTION_CHARS} 字"
        );
        let target = target.context("缺少 target 字段")?;
        ensure!(
            builtin(target).is_some(),
            "target 与内置场景或职业不匹配，请用 wow skills 查看可用目标"
        );
        let limit = if target.starts_with("combat/") {
            MAX_COMBAT_CHARS
        } else {
            MAX_SCENE_CHARS
        };
        let body = body.trim();
        ensure!(!body.is_empty(), "请在文件头后填写策略正文");
        ensure!(
            body.chars().count() <= limit,
            "此类 Skill 的正文不能超过 {limit} 字"
        );
        Ok(Self {
            name: name.into(),
            description: description.into(),
            target: target.into(),
            body: body.into(),
        })
    }

    pub fn read(path: &Path) -> Result<Self> {
        use std::path::{Component, Prefix};

        let name = path.to_string_lossy();
        // File pickers and canonicalize() can return a \\?\C:\... prefix.
        // Accept that disk form without treating UNC and devices as files.
        let local_disk = match path.components().next() {
            Some(Component::Prefix(prefix)) => {
                matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            _ => !matches!(name.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..]),
        };
        ensure!(
            local_disk && !name.contains("://"),
            "请选择本机磁盘上的 Skill 文件"
        );
        let info = path
            .symlink_metadata()
            .context("无法读取 Skill 文件信息，请核对文件路径")?;
        ensure!(info.is_file(), "需要普通文件，不能选择目录、链接或设备");
        ensure!(
            info.len() <= MAX_FILE_BYTES as u64,
            "Skill 文件不能超过 16 KiB"
        );
        // Bound the read as well in case the file changes after metadata().
        let mut bytes = Vec::new();
        File::open(path)
            .context("无法打开 Skill 文件")?
            .take((MAX_FILE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .context("读取 Skill 文件失败")?;
        ensure!(bytes.len() <= MAX_FILE_BYTES, "Skill 文件不能超过 16 KiB");
        Self::parse(std::str::from_utf8(&bytes).context("请将 Skill 文件保存为 UTF-8 编码")?)
    }

    pub fn source(&self) -> String {
        format!(
            "---\nname: {}\ndescription: {}\ntarget: {}\n---\n{}\n",
            self.name, self.description, self.target, self.body
        )
    }
}

/// Start from a known strategy. Keep editing hints in metadata so they
/// never reach the model, even if the user tests the template as-is.
pub fn template(target: &str, name: &str) -> Result<String> {
    validate_name(name)?;
    let builtin = builtin(target).context("target 未知，请用 wow skills 查看场景和职业标识")?;
    let summary = builtin
        .source
        .lines()
        .find_map(|line| line.strip_prefix("description: "))
        .context("内置策略缺少说明")?;
    let skill = CustomSkill {
        name: name.into(),
        description: format!("{summary}（可编辑下方正文，填写自己的处理顺序）"),
        target: target.into(),
        body: builtin.body().replace("\r\n", "\n"),
    };
    Ok(skill.source())
}

#[derive(Clone, Debug, Default)]
pub struct Selection {
    active: BTreeMap<String, CustomSkill>,
}

impl Selection {
    pub fn insert(&mut self, skill: CustomSkill) {
        self.active.insert(skill.target.clone(), skill);
    }

    pub fn get(&self, target: &str) -> Option<&CustomSkill> {
        self.active.get(target)
    }

    fn body(&self, builtin: Skill) -> &str {
        self.get(builtin.id)
            .map_or_else(|| builtin.body(), |custom| custom.body.as_str())
    }

    pub fn guidance(&self, stage: &Stage, class: Option<&str>) -> String {
        let mut text = self.body(scene(stage)).to_owned();
        if matches!(stage, Stage::Hunt)
            && let Some(skill) = class.and_then(combat)
        {
            text.push_str("\n\n");
            text.push_str(self.body(skill));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::skills::{builtin_source, guidance, targets};
    use std::{
        collections::HashSet,
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn doc(target: &str, body: &str) -> String {
        format!("---\nname: local-test\ndescription: 开发版\ntarget: {target}\n---\n{body}\n")
    }

    #[test]
    fn all_targets_have_a_customizable_template_and_metadata_is_not_a_prompt() {
        let ids = targets();
        assert_eq!(ids.len(), 19);
        assert_eq!(ids.iter().copied().collect::<HashSet<_>>().len(), ids.len());
        for target in ids {
            let source = template(target, "my-test-2").unwrap();
            let parsed = CustomSkill::parse(&source).unwrap();
            assert_eq!(parsed.source(), source);
            assert_eq!(parsed.target, target);
            assert_eq!(
                parsed.body,
                builtin(target).unwrap().body().replace("\r\n", "\n")
            );
            assert!(!parsed.body.contains("可编辑下方正文"));
            assert!(builtin_source(target).unwrap().starts_with("---"));
        }
        assert!(template("combat/archmage", "mine").is_err());
        assert!(builtin_source("../turn-in-quest").is_none());
    }

    #[test]
    fn normalized_headers_round_trip_and_only_the_body_enters_guidance() {
        let src = "\u{feff}---\r\ndescription: 用户: 说明\r\ntarget: turn-in-quest\r\nname: my-quest\r\n---\r\n# 我的交付\r\n\r\n---\r\n不重复点击。\r\n";
        let custom = CustomSkill::parse(src).unwrap();
        assert_eq!(custom.description, "用户: 说明");
        assert_eq!(custom.body, "# 我的交付\n\n---\n不重复点击。");
        assert_eq!(custom, CustomSkill::parse(&custom.source()).unwrap());
        let mut active = Selection::default();
        active.insert(custom);
        assert_eq!(
            active.guidance(&Stage::TurnIn, Some("法师")),
            "# 我的交付\n\n---\n不重复点击。"
        );
    }

    #[test]
    fn replacing_one_target_keeps_other_scenes_classes_and_snapshots_unchanged() {
        let mut active = Selection::default();
        active.insert(CustomSkill::parse(&doc("combat/mage", "法师补充")).unwrap());
        assert_eq!(
            active.guidance(&Stage::Hunt, Some("法师")),
            format!("{}\n\n法师补充", guidance(&Stage::Hunt, None))
        );
        active.insert(CustomSkill::parse(&doc("hunt-monster", "击杀策略")).unwrap());
        let frozen = active.clone();
        active.insert(CustomSkill::parse(&doc("hunt-monster", "第二种策略")).unwrap());
        assert_eq!(active.get("hunt-monster").unwrap().body, "第二种策略");
        assert_eq!(
            frozen.guidance(&Stage::Hunt, Some("法师")),
            "击杀策略\n\n法师补充"
        );
        assert_eq!(
            active.guidance(&Stage::Hunt, Some("法师")),
            "第二种策略\n\n法师补充"
        );
        assert!(
            active
                .guidance(&Stage::Hunt, Some("战士"))
                .contains("# 战士战斗")
        );
        assert_eq!(
            active.guidance(&Stage::Hunt, Some("../../combat/mage")),
            "第二种策略"
        );
        assert_eq!(
            active.guidance(&Stage::TurnIn, Some("法师")),
            guidance(&Stage::TurnIn, None)
        );
    }

    #[test]
    fn strict_headers_cannot_change_the_catalog_or_hide_other_fields() {
        let good = doc("turn-in-quest", "先看面板。");
        for bad in [
            good.replacen("---", "", 1),
            good.replace("\n---\n", "\n--- extra\n"),
            good.replace("name: local-test\n", ""),
            good.replace("description: 开发版\n", ""),
            good.replace("target: turn-in-quest\n", ""),
            good.replace("description: 开发版", "description:    "),
            good.replace("description: 开发版", "description: 一\ndescription: 二"),
            good.replace("name: local-test", "name: local-test\nname: second"),
            good.replace(
                "target: turn-in-quest",
                "target: turn-in-quest\ntarget: combat/mage",
            ),
            good.replace(
                "description: 开发版",
                "description: 开发版\nscript: example.js",
            ),
            good.replace("name: local-test", "name：local-test"),
            good.replace("target: turn-in-quest", "target: ../combat/mage"),
            good.replace("target: turn-in-quest", "target: mage"),
            good.replace("target: turn-in-quest", "target: combat\\mage"),
            good.replace("先看面板。", " "),
        ] {
            assert!(CustomSkill::parse(&bad).is_err(), "{bad:?}");
        }
        for bad in [
            "", "汉字", "ABC", "-mine", "mine-", "a--b", "a_b", "a/b", "con", "nul", "prn", "aux",
            "com1", "lpt9",
        ] {
            assert!(template("navigate", bad).is_err(), "{bad:?}");
        }
        for c in [
            '\0', '\u{0008}', '\u{001b}', '\t', '\r', '\u{200b}', '\u{202e}', '\u{2067}',
            '\u{feff}',
        ] {
            assert!(CustomSkill::parse(&doc("navigate", &format!("前{c}后"))).is_err());
        }
    }

    #[test]
    fn enforce_bytes_and_unicode_characters_at_the_exact_boundaries() {
        let key = "x".repeat(MAX_NAME_CHARS);
        assert!(template("navigate", &key).is_ok());
        assert!(template("navigate", &format!("{key}x")).is_err());
        let desc = "说".repeat(MAX_DESCRIPTION_CHARS);
        let s = doc("navigate", "正文").replace("开发版", &desc);
        assert!(CustomSkill::parse(&s).is_ok());
        assert!(CustomSkill::parse(&s.replace(&desc, &format!("{desc}明"))).is_err());
        for (target, n) in [
            ("turn-in-quest", MAX_SCENE_CHARS),
            ("combat/mage", MAX_COMBAT_CHARS),
        ] {
            assert!(CustomSkill::parse(&doc(target, &"战".repeat(n))).is_ok());
            assert!(CustomSkill::parse(&doc(target, &"战".repeat(n + 1))).is_err());
        }
        let mut s = doc("navigate", "原文");
        s.push_str(&" ".repeat(MAX_FILE_BYTES - s.len()));
        assert!(CustomSkill::parse(&s).is_ok());
        s.push(' ');
        assert!(CustomSkill::parse(&s).is_err());
    }

    #[test]
    fn reads_bounded_utf8_local_files_and_never_silently_repairs_bad_input() {
        for rejected in [
            r"\\server\share\SKILL.md",
            "//server/share/SKILL.md",
            r"\\?\UNC\server\share\SKILL.md",
            r"\\.\PIPE\skill",
            "https://example.invalid/SKILL.md",
        ] {
            assert!(
                CustomSkill::read(Path::new(rejected))
                    .unwrap_err()
                    .to_string()
                    .contains("本机")
            );
        }
        let file = std::env::temp_dir().join(format!(
            "xideng-skill-{}-{}.md",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let input = doc("navigate", "先看地标。");
        fs::write(&file, format!("\u{feff}{}", input.replace('\n', "\r\n"))).unwrap();
        assert_eq!(CustomSkill::read(&file).unwrap().body, "先看地标。");
        assert_eq!(
            CustomSkill::read(&file.canonicalize().unwrap())
                .unwrap()
                .body,
            "先看地标。"
        );
        fs::write(&file, [0xff, 0xfe, 0x41]).unwrap();
        assert!(
            CustomSkill::read(&file)
                .unwrap_err()
                .to_string()
                .contains("UTF-8")
        );
        fs::write(&file, vec![b' '; MAX_FILE_BYTES + 1]).unwrap();
        assert!(
            CustomSkill::read(&file)
                .unwrap_err()
                .to_string()
                .contains("16 KiB")
        );
        fs::remove_file(&file).unwrap();
        assert!(CustomSkill::read(&file).is_err());
        assert!(CustomSkill::read(file.parent().unwrap()).is_err());
    }
}
