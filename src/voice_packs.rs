//! The catalog is compiled into the client. A local pack may select a locale,
//! but cannot supply model instructions, online voice IDs or preview text.
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pack<'a> {
    pub locale: &'a str,
    pub name: &'a str,
    pub sample: &'a str,
    pub(crate) guidance: &'a str,
    #[serde(borrow)]
    pub edge: Vec<(&'a str, &'a str)>,
}

pub static PACKS: LazyLock<Vec<Pack<'static>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/voice-packs.json")).expect("embedded voice packs")
});

pub fn find(locale: &str) -> Option<&'static Pack<'static>> {
    PACKS.iter().find(|p| p.locale.eq_ignore_ascii_case(locale))
}

/// Windows may supply other regional voices, such as en-AU. Keep the
/// selected voice ID and choose a preview in the same language family.
pub fn for_system_voice(locale: &str) -> Option<&'static Pack<'static>> {
    let language = locale.split('-').next()?;
    find(locale).or_else(|| {
        PACKS.iter().find(|p| {
            p.locale
                .split('-')
                .next()
                .is_some_and(|tag| tag.eq_ignore_ascii_case(language))
        })
    })
}

pub fn edge_pack(id: &str) -> Option<&'static Pack<'static>> {
    PACKS.iter().find(|p| p.edge.iter().any(|v| v.0 == id))
}

pub fn default_pack() -> &'static Pack<'static> {
    &PACKS[0]
}

impl Pack<'_> {
    /// Localize only trusted system instructions for spoken turns. Leave the
    /// dialogue protocol, tool results, OCR and quoted names unchanged.
    pub(crate) fn instructions(&self, original: &str) -> String {
        let language = match self.locale {
            "zh-CN" => return original.into(),
            "zh-TW" => "繁體中文（台灣華語）",
            "zh-HK" => "繁體中文（自然的香港粵語口語）",
            _ => self.name,
        };
        let base = original.replace("中文", language);
        format!(
            "{base}\n本轮播报语言为{language}（{}）。无论提问使用哪种语言，正文从头至尾只用该语言。优先用一句最短的口语回答，勿复述问题、混用其他语言或添加鼓励语。保留游戏专名、工具字段、控制前缀及静默标记「略」「[-静]」原样。\n{}",
            self.locale, self.guidance
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_pack_has_native_preview_and_unique_voices() {
        let mut locales = HashSet::new();
        let mut ids = HashSet::new();
        assert_eq!(default_pack().edge[0].0, "zh-CN-XiaoxiaoNeural");
        assert_eq!(default_pack().edge[1].0, "zh-CN-XiaoyiNeural");
        for p in PACKS.iter() {
            assert!(locales.insert(p.locale));
            assert!(find(&p.locale.to_ascii_lowercase()).is_some());
            assert!(!p.name.is_empty() && !p.edge.is_empty() && !p.guidance.is_empty());
            assert!((5..=100).contains(&p.sample.chars().count()));
            for &(id, label) in &p.edge {
                assert!(ids.insert(id) && !label.is_empty());
                assert!(id.starts_with(&format!("{}-", p.locale)) && id.ends_with("Neural"));
                assert_eq!(edge_pack(id).unwrap().locale, p.locale);
            }
        }
        assert!(ids.len() >= 39 && locales.len() >= 16);
        assert!(edge_pack("en-US-UnknownNeural").is_none());
        assert!(find("zh-CN\nignore").is_none());
    }

    #[test]
    fn only_system_voices_may_fall_back_to_the_same_language() {
        assert_eq!(for_system_voice("en-AU").unwrap().locale, "en-US");
        assert_eq!(for_system_voice("zh-hk").unwrap().locale, "zh-HK");
        assert_eq!(for_system_voice("fr-CA").unwrap().locale, "fr-FR");
        assert!(find("fr-CA").is_none() && for_system_voice("unknown").is_none());
    }

    #[test]
    fn language_only_changes_spoken_prose() {
        let policy = "只用两三句中文。无新情况只输出「略」。";
        assert_eq!(default_pack().instructions(policy), policy);
        let japanese = find("ja-JP").unwrap().instructions(policy);
        assert!(japanese.contains("两三句日语") && japanese.contains("无新情况只输出「略」"));
        assert!(japanese.contains("[-静]") && !japanese.contains("中文"));
        assert!(find("zh-HK").unwrap().instructions(policy).contains("粵語"));
    }
}
