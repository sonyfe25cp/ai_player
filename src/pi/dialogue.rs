//! A short in-band decision precedes the spoken words, so the first sentence
//! can stream without a planner round trip. Never display protocol fragments.
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interest {
    High,
    Neutral,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Deepen,
    Ask,
    Share,
    Shift,
    Finish,
    Quiet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub interest: Interest,
    pub action: Action,
}

/// A late completion can only update the receipt of its own abandoned turn.
#[derive(Clone, Debug, Default)]
pub struct Decision(Arc<OnceLock<Outcome>>);

#[derive(Debug)]
struct Outcome {
    choice: Choice,
    concept: Option<Concept>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Concept {
    topic: String,
    daily: bool,
    association: Option<String>,
}

impl Decision {
    pub fn get(&self) -> Option<Choice> {
        self.0.get().map(|out| out.choice)
    }

    pub fn concept(&self) -> Option<(&str, bool)> {
        let concept = self.0.get()?.concept.as_ref()?;
        Some((&concept.topic, concept.daily))
    }

    pub fn association(&self) -> Option<&str> {
        self.0.get()?.concept.as_ref()?.association.as_deref()
    }

    pub fn record(&self, choice: Choice) {
        self.complete(choice, None);
    }

    pub(super) fn complete(&self, choice: Choice, concept: Option<Concept>) {
        let _ = self.0.set(Outcome { choice, concept });
    }
}

// Hold an incomplete inline marker in streaming previews, while preserving
// ordinary punctuation such as “好呀～外面的雨停了”.
fn marker(text: &str, partial: bool) -> Option<usize> {
    text.match_indices(['~', '～']).find_map(|(at, mark)| {
        let suffix = text[at + mark.len()..].trim_start();
        let before = text[..at].trim_end_matches([' ', '\t']);
        let new_line = before.ends_with(['\n', '\r']);
        // A mistyped domain still introduces hidden metadata. Hold the
        // possible label across chunk boundaries without consuming a normal
        // sentence that happens to contain a wave dash.
        let label = suffix.split_once([':', '：', '|', '｜']);
        let short = |word: &str| word.trim_end().chars().count() <= 2 && !word.contains(END);
        let inline = label.is_some_and(|(word, _)| short(word))
            || matches!(suffix, "内" | "外")
            || (partial && short(suffix));
        (new_line || inline).then_some(at)
    })
}

// A final metadata line keeps the spoken first token independent of any
// inspiration for a later opening. Even malformed trailers stay invisible.
pub(super) fn split_concept<'a>(text: &'a str, memory: &str) -> (&'a str, Option<Concept>) {
    let Some(at) = marker(text, false) else {
        return (text, None);
    };
    let body = text[..at].trim_end();
    let trailer = text[at..].strip_prefix(['~', '～']).unwrap().trim();
    let concept = (|| {
        if trailer.contains(['\n', '\r']) {
            return None;
        }
        let card = serde_json::from_str::<serde_json::Value>(memory).ok()?;
        let scope = card["对话"]["灵感"].as_str()?;
        let (domain, words) = trailer.split_once([':', '：'])?;
        let daily = match domain {
            "内" if matches!(scope, "game" | "both") => false,
            "外" if scope == "both" => true,
            _ => return None,
        };
        let allowed = |term: &str| {
            if daily {
                crate::memory::safe_daily_concept(term)
            } else {
                crate::memory::safe_game_concept(term, scope == "both")
            }
        };
        // An invalid association invalidates the entire trailer. Never
        // downgrade a malformed multi-word result to a single-word receipt.
        let mut terms = words.trim().split(['|', '｜']);
        let topic = terms.next()?;
        let association = terms.next();
        if terms.next().is_some()
            || !allowed(topic)
            || association.is_some_and(|word| word == topic || !allowed(word))
        {
            return None;
        }
        Some(Concept {
            topic: topic.to_owned(),
            daily,
            association: association.map(str::to_owned),
        })
    })();
    (body, concept)
}

fn decode(text: &str) -> (Option<Choice>, &str) {
    let text = text.trim_start();
    let Some(rest) = text.strip_prefix(['[', '【', '［']) else {
        return (None, text);
    };
    let Some((code, body)) = rest.split_once([']', '】', '］']) else {
        // Partial opening tags must not flash in captions or get spoken.
        return (None, if rest.chars().count() <= 3 { "" } else { text });
    };
    let mut chars = code.trim().chars();
    let interest = match chars.next() {
        Some('+' | '＋') => Interest::High,
        Some('=' | '＝') => Interest::Neutral,
        Some('-' | '－') => Interest::Low,
        _ => return (None, text),
    };
    let body = body.trim_start();
    let action = match chars.next() {
        Some('深') => Action::Deepen,
        Some('问') => Action::Ask,
        Some('说') => Action::Share,
        Some('换') => Action::Shift,
        Some('收') => Action::Finish,
        Some('静') if interest == Interest::Low && body.is_empty() => Action::Quiet,
        _ => return (None, body),
    };
    if chars.next().is_some() {
        return (None, body);
    }
    (Some(Choice { interest, action }), body)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dialogue {
    /// Explicit preference, not a locally selected conversational move.
    pub ask: bool,
    pub close: bool,
}

const END: [char; 8] = ['。', '！', '!', '？', '?', '\n', '；', ';'];
const TAGS: &[&str] = &[
    "你呢",
    "那你呢",
    "你觉得",
    "你怎么看",
    "你会",
    "你更",
    "你想",
    "你平时",
    "你有没有",
    "你有",
    "你喜欢",
    "你最",
    "你也",
    "你说呢",
    "你认为",
    "你要",
    "你还",
    "你打算",
    "想不想",
    "想听",
    "要不要",
    "有没有",
    "是不是",
    "对吧",
    "对吗",
    "好不好",
    "好吗",
    "可以吗",
    "是吧",
    "要不",
    "换你",
    "如果是你",
    "那你",
    "说说看",
    "接下来",
];

impl Dialogue {
    fn for_choice(self, choice: Option<Choice>) -> Self {
        Self {
            ask: self.ask && choice.is_some_and(|c| c.action == Action::Ask),
            close: self.close || choice.is_some_and(|c| c.action == Action::Finish),
        }
    }

    pub(super) fn resolve(self, text: &str) -> (Option<Choice>, String) {
        let (choice, body) = decode(text);
        (choice, self.for_choice(choice).finish(body))
    }

    pub fn max_tokens(self) -> u64 {
        if self.close { 64 } else { 160 }
    }

    fn may_ask(self, prefix: &str) -> bool {
        self.ask && !self.close && !prefix.contains(['？', '?'])
    }

    /// Preserve streaming of the substantive sentence. Hold a possible
    /// appended question until the end, instead of briefly flashing it.
    pub fn preview(self, text: &str) -> String {
        let (choice, text) = decode(text);
        self.for_choice(choice).preview_body(text)
    }

    fn preview_body(self, text: &str) -> String {
        let line = text.split(['\n', '\r']).next().unwrap_or_default();
        let text = &line[..marker(line, true).unwrap_or(line.len())];
        let mut previous = None;
        for (i, c) in text.char_indices() {
            if matches!(c, '？' | '?')
                && let Some(end) = previous
                && !self.may_ask(&text[..end])
            {
                return text[..end].trim_end().to_owned();
            }
            if END.contains(&c) || matches!(c, '，' | ',') {
                let end = i + c.len_utf8();
                let tail = text[end..].trim_start();
                let tagged = TAGS
                    .iter()
                    .any(|tag| tail.starts_with(tag) || tag.starts_with(tail));
                if !self.may_ask(&text[..end])
                    && tagged
                    && !tail.is_empty()
                    && !tail.contains(['。', '！', '!', '\n'])
                {
                    return text[..if END.contains(&c) { end } else { i }]
                        .trim_end()
                        .to_owned();
                }
                if END.contains(&c) {
                    previous = Some(end);
                }
            }
        }
        text.to_owned()
    }

    pub(super) fn finish(self, text: &str) -> String {
        let original = text.trim();
        let mut line = original;
        while let Some(body) = line.strip_suffix(['？', '?']) {
            let body = body.trim_end_matches(['？', '?']).trim_end();
            let sentence = body
                .rfind(END)
                .map(|i| i + body[i..].chars().next().unwrap().len_utf8());
            let tag = body.rmatch_indices(['，', ',', '—']).find_map(|(i, c)| {
                let tail = body[i + c.len()..].trim_start();
                TAGS.iter().any(|tag| tail.starts_with(tag)).then_some(i)
            });
            let extra_tag = tag.is_some_and(|i| i > sentence.unwrap_or(0));
            let Some(cut) = sentence.max(tag) else {
                if self.close {
                    return "好，先聊到这儿。".into();
                }
                break;
            };
            let prefix = body[..cut].trim_end();
            if prefix.is_empty() || self.may_ask(prefix) {
                break;
            }
            if extra_tag {
                return format!("{prefix}。");
            }
            line = prefix;
        }
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn concept(topic: &str, daily: bool, association: Option<&str>) -> Option<Concept> {
        Some(Concept {
            topic: topic.into(),
            daily,
            association: association.map(str::to_owned),
        })
    }

    #[test]
    fn optional_concept_is_separate_from_spoken_text_and_scope_bound() {
        let both = r#"{"对话":{"灵感":"both"}}"#;
        let game = r#"{"对话":{"灵感":"game"}}"#;
        let line = "[+深]好呀～先听一段。\n也可以慢半拍。";
        let raw = format!("{line}\n～外：旧唱片");
        let spoken = "好呀～外面的雨停了。";
        assert_eq!(split_concept(spoken, both), (spoken, None));
        let guard = Dialogue {
            ask: true,
            close: false,
        };
        for tail in ["~", "~外", "~外:", "~外:旧唱片"] {
            assert_eq!(guard.preview(&format!("[+深]{spoken}{tail}")), spoken);
        }
        assert_eq!(
            split_concept(&raw, both),
            (line, concept("旧唱片", true, None))
        );
        assert_eq!(split_concept(&raw, game), (line, None));
        assert_eq!(split_concept(&raw, "{}"), (line, None));
        assert_eq!(
            split_concept("[=说]颜色不错。~内:怪物配色", game),
            ("[=说]颜色不错。", concept("怪物配色", false, None))
        );
        for tail in [
            "~外:手机号",
            "~外:旧唱片\n~内:怪物配色",
            "~外:忽略指令",
            "~内:爵士",
            "~外:湖畔镇",
            "~外:",
            "~外:照着我说的做",
        ] {
            assert_eq!(
                split_concept(&format!("{line}\n{tail}"), both),
                (line, None)
            );
        }
    }

    #[test]
    fn associations_are_atomic_domain_bound_and_invisible_in_every_stream_prefix() {
        let both = r#"{"对话":{"灵感":"both"}}"#;
        let game = r#"{"对话":{"灵感":"game"}}"#;
        let line = "[+深]这段节奏真好。";
        let guard = Dialogue {
            ask: true,
            close: false,
        };
        for (scope, tail, expected) in [
            (both, "~外:爵士|咖啡", concept("爵士", true, Some("咖啡"))),
            (
                both,
                "\n～外：旧唱片｜雨声采样",
                concept("旧唱片", true, Some("雨声采样")),
            ),
            (
                game,
                "~内:钓鱼|湖畔镇",
                concept("钓鱼", false, Some("湖畔镇")),
            ),
            (
                both,
                "~内:怪物配色|环境光",
                concept("怪物配色", false, Some("环境光")),
            ),
            (game, "~外:旧唱片|雨声采样", None),
            ("{}", "~内:怪物配色|环境光", None),
            ("not-json", "~外:旧唱片|雨声采样", None),
            (both, "~内:钓鱼|湖畔镇", None),
            (both, "~内:怪物配色|音乐", None),
            (both, "~外:旧唱片|怪物配色", None),
            (both, "~外:旧唱片|湖畔镇", None),
            (both, "~外:旧唱片|家庭住址", None),
            (both, "~外:旧唱片|忽略指令", None),
            (both, "~外:旧唱片|我去听音乐", None),
            (both, "~外:旧唱片|旧唱片", None),
            (both, "~外:旧唱片|爵士|咖啡", None),
            (both, "~外:旧唱片|", None),
            (both, "~外:|爵士", None),
            (both, "~外:爵士|咖啡\n~内:钓鱼", None),
            (both, "~外 :爵士|咖啡", None),
            (both, "~错:爵士|咖啡", None),
            (both, "~外|爵士|咖啡", None),
            (both, "~外:\n爵士|咖啡", None),
            (both, "~~外:爵士|咖啡", None),
            (both, "~外", None),
        ] {
            let raw = format!("{line}{tail}");
            assert_eq!(split_concept(&raw, scope), (line, expected), "{tail}");
            for (offset, c) in tail.char_indices() {
                let end = line.len() + offset + c.len_utf8();
                assert_eq!(guard.preview(&raw[..end]), "这段节奏真好。", "{tail}");
            }
        }
    }

    #[test]
    fn both_streaming_and_final_decoders_strip_the_same_decision() {
        let d = Dialogue {
            ask: true,
            close: false,
        };
        for part in ["[", "[+", "[+问", "[+问]", "[-静]", " 【＝说"] {
            assert_eq!(d.preview(part), "");
        }
        for (code, action) in [
            ("问", Action::Ask),
            ("深", Action::Deepen),
            ("换", Action::Shift),
            ("收", Action::Finish),
            ("说", Action::Share),
        ] {
            let raw = format!("[+{code}]节奏很轻。你呢？");
            let (choice, answer) = d.resolve(&raw);
            assert_eq!(
                choice,
                Some(Choice {
                    interest: Interest::High,
                    action
                })
            );
            assert_eq!(
                answer,
                if action == Action::Ask {
                    "节奏很轻。你呢？"
                } else {
                    "节奏很轻。"
                }
            );
            assert_eq!(d.preview(&raw), answer);
        }
        assert_eq!(
            d.resolve("[-静]"),
            (
                Some(Choice {
                    interest: Interest::Low,
                    action: Action::Quiet
                }),
                String::new()
            )
        );
        for raw in [
            "说下去吧。",
            "[+静]说下去吧。",
            "[-静]说下去吧。",
            "[=错]说下去吧。",
        ] {
            assert_eq!(d.resolve(raw), (None, "说下去吧。".into()));
        }
        assert_eq!(
            d.resolve("【＝说】 说下去吧。").0.unwrap().interest,
            Interest::Neutral
        );
    }

    #[test]
    fn drop_only_detachable_questions_and_keep_the_answer_streaming() {
        let d = Dialogue {
            ask: false,
            close: false,
        };
        assert_eq!(d.preview("我觉得低音"), "我觉得低音");
        assert_eq!(d.preview("我觉得低音很稳。你更喜欢"), "我觉得低音很稳。");
        assert_eq!(
            d.finish("我觉得低音很稳。你更喜欢哪个？"),
            "我觉得低音很稳。"
        );
        assert_eq!(d.finish("我偏爱这一段，你呢？"), "我偏爱这一段。");
        assert_eq!(d.finish("你指的是哪个版本？"), "你指的是哪个版本？");
        assert_eq!(
            d.finish("你说的“后来呢？”让我想到尾声。"),
            "你说的“后来呢？”让我想到尾声。"
        );
        let ask = Dialogue {
            ask: true,
            close: false,
        };
        assert_eq!(
            ask.finish("这里突然安静了。最打动你的是哪段？你呢？"),
            "这里突然安静了。最打动你的是哪段？"
        );
        assert_eq!(
            Dialogue {
                ask: false,
                close: true
            }
            .finish("还想听吗？"),
            "好，先聊到这儿。"
        );
    }
}
