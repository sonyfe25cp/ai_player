//! Compare only what was actually spoken with the answer for the same turn.
//! Matching keys never go to TTS. Keep the model's wording for new advice,
//! especially negation, conditions, amounts and the subject of a statement.

fn has(text: &str, words: &str) -> bool {
    words.split_whitespace().any(|word| text.contains(word))
}

// Break a positive observation like “技能栏有潜行、剔骨等技能图标” into
// independently comparable items. Never do this for instructions or guesses.
fn skill_icons(part: &str) -> Option<Vec<&str>> {
    let s = part
        .trim_start_matches("因为")
        .trim_start_matches('因')
        .trim_start_matches("以及")
        .trim_start_matches("依据是")
        .trim();
    let bar = ["技能栏", "动作条", "快捷栏"]
        .into_iter()
        .find_map(|name| s.strip_prefix(name))?;
    let list = "有 还有 上有 里有 中有 能看到 还能看到 可见 中可见 中的 里的 上的"
        .split_whitespace()
        .find_map(|prefix| bar.strip_prefix(prefix))?;
    let list = list
        .strip_suffix("图标支持")
        .or_else(|| list.strip_suffix("图标"))?;
    if has(list, "不 未 还没 可能 应该 建议 似乎 或 如果 但") {
        return None;
    }
    let names = match list.split_once('等') {
        Some((names, suffix)) if suffix.is_empty() || suffix.ends_with("技能") => names,
        Some(_) => return None,
        None => list,
    };
    names
        .split(['、', '与', '和'])
        .map(|name| {
            let name = name
                .trim()
                .trim_matches(['“', '”', '「', '」', '《', '》', '"']);
            ((2..=8).contains(&name.chars().count()) && name.chars().all(char::is_alphabetic))
                .then_some(name)
        })
        .collect()
}

fn clauses(text: &str, seen_icons: &mut Vec<String>) -> Vec<String> {
    let mut parts = Vec::new();
    let before = seen_icons.len();
    let mut icon_position = None;
    for sentence in text.split(['。', '！', '!', '?', '？', '；', ';', '\n']) {
        let clean = sentence.replace(['*', '`', '#', '_'], "");
        let clean = clean.trim().trim_start_matches(['-', '•', '>']).trim();
        // A condition must stay attached to the action it qualifies.
        let conditional = has(clean, "如果 假如 若 只有 除非 否则 即使 一旦");
        for part in clean.split(|c| !conditional && matches!(c, '，' | ',' | '：' | ':')) {
            let part = part.trim().trim_end_matches('.');
            if let Some(icons) = skill_icons(part) {
                for name in icons {
                    if !seen_icons.iter().any(|seen| seen == name) {
                        icon_position.get_or_insert(parts.len());
                        seen_icons.push(name.to_owned());
                    }
                }
            } else if !part.is_empty() {
                parts.push(part.to_owned());
            }
        }
    }
    // Speak new icons once at the place where they first appeared, even if
    // the final answer named them across several clauses.
    if let Some(index) = icon_position
        && let Some((last, others)) = seen_icons[before..].split_last()
    {
        let names = if others.is_empty() {
            last.clone()
        } else {
            format!("{}和{last}", others.join("、"))
        };
        let verb = if before > 0 { "还有" } else { "有" };
        parts.insert(index, format!("技能栏{verb}{names}图标"));
    }
    parts
}

fn key(text: &str) -> String {
    let mut k: String = text
        .chars()
        .filter(|c| c.is_alphanumeric() || "%/-+.".contains(*c))
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            _ => c.to_ascii_lowercase(),
        })
        .collect();
    for (from, to) in [
        ("盗贼", "潜行者"),
        ("潜行者潜行者", "潜行者"),
        ("动作条", "技能栏"),
        ("快捷栏", "技能栏"),
        ("血量", "生命值"),
        ("黄色能量条", "能量条"),
        ("黄色的能量条", "能量条"),
        ("任务面板", "任务日志"),
        ("查看任务日志", "打开任务日志"),
        ("单独引一只", "单拉"),
        ("单拉一只", "单拉"),
        ("一次只拉一只", "单拉"),
        ("一次只打一只", "单拉"),
        ("逐个击杀", "单拉"),
        ("怪物", "怪"),
        ("不要", "别"),
        ("不建议", "别"),
        ("往", "向"),
        ("向左走", "向左"),
        ("向右走", "向右"),
        ("任务进度为", "任务进度"),
        ("任务进度是", "任务进度"),
    ] {
        k = k.replace(from, to);
    }
    let mut rest = k.as_str();
    while let Some(tail) = "复核后 复核结果 更正 补充 依据是 依据为 根据画面 从画面看 看起来 我判断 推测 猜测 应该 可能 大概率 更像 像是 疑似 这名角色 你的 你 是一名 是个 本人 头像框显示 头像显示 目前 现在 当前 角色 职业为 职业是 等级为 等级是 而是 是 建议 优先 请 先 再 然后"
        .split_whitespace().find_map(|s| rest.strip_prefix(s)) {
        rest = tail;
    }
    match rest {
        "头像框的能量条"
        | "头像下方是能量条"
        | "头像框下方是能量条"
        | "头像下方的能量条"
        | "头像框下方的能量条" => "能量条".into(),
        _ => rest.to_owned(),
    }
}

/// Only reduce standalone identity claims. Never extract the player's level
/// from a quest, enemy, gear requirement or the name of a class ability.
fn identity(k: &str) -> Option<(&str, &str)> {
    let (level, class) = match k.split_once('级') {
        Some((n, class)) if n.parse::<u8>().is_ok() => (n, class.trim_start_matches('的')),
        _ => ("", k),
    };
    let known =
        "战士 圣骑士 猎人 潜行者 牧师 死亡骑士 萨满祭司 法师 术士 武僧 德鲁伊 恶魔猎手 唤魔师";
    (known.split_whitespace().any(|s| s == class) || (!level.is_empty() && class.is_empty()))
        .then_some((level, class))
}

fn conflicts(old: &str, new: &str) -> bool {
    if old == new || old.is_empty() || new.is_empty() {
        return false;
    }
    for negation in ["别", "不", "不能", "不应", "未", "没有", "不是"] {
        if old.strip_prefix(negation) == Some(new) || new.strip_prefix(negation) == Some(old) {
            return true;
        }
    }
    for (a, b) in [
        ("左", "右"),
        ("向东", "向西"),
        ("向南", "向北"),
        ("已完成", "未完成"),
    ] {
        if (new.contains(a) && new.replace(a, b) == old)
            || (new.contains(b) && new.replace(b, a) == old)
        {
            return true;
        }
    }
    // The number may be a level, quantity or progress. Require the rest of
    // the claim to match, so 30% health and 40% mana are not contradictory.
    let shape = |s: &str| {
        s.split(|c: char| c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("#")
    };
    old.contains(|c: char| c.is_ascii_digit())
        && new.contains(|c: char| c.is_ascii_digit())
        && shape(old) == shape(new)
}

/// None means that there is nothing else to speak. Chat and history always
/// retain the complete final answer, even when all its clauses were heard.
pub fn difference(question: &str, preliminary: &str, final_text: &str) -> Option<String> {
    if preliminary.trim().is_empty() {
        return (!final_text.trim().is_empty()).then(|| final_text.trim().to_owned());
    }
    let mut heard = Vec::new();
    let mut seen_icons = Vec::new();
    for part in clauses(preliminary, &mut seen_icons) {
        // The draft often gives a reason and then names the class in one clause.
        if !has(&part, "不是 无法 不能 不确定 队友 敌人 目标")
            && let Some((_, claim)) = part.rsplit_once("推测是")
            && let claim = key(claim)
            && identity(&claim).is_some()
        {
            heard.push(claim);
        }
        heard.push(key(&part));
    }
    let original = heard.len();
    let mut corrections = Vec::new();
    let mut additions = Vec::new();
    let player = !has(question, "目标 队友 敌人 怪物") || has(question, "本人 自己 我的职业 我是");
    for mut part in clauses(final_text, &mut seen_icons) {
        let k = key(&part);
        if k.is_empty()
            || heard.contains(&k)
            || matches!(
                k.as_str(),
                "没错" | "正确" | "一致" | "和初答一致" | "依据" | "练级建议"
            )
        {
            continue;
        }
        let mut corrected = heard[..original].iter().any(|old| conflicts(old, &k));
        if player && let Some((level, class)) = identity(&k) {
            let known: Vec<_> = heard.iter().filter_map(|s| identity(s)).collect();
            let new_level = !level.is_empty() && !known.iter().any(|p| p.0 == level);
            let new_class = !class.is_empty() && !known.iter().any(|p| p.1 == class);
            if !new_level && !new_class {
                continue;
            }
            corrected |= heard[..original]
                .iter()
                .filter_map(|s| identity(s))
                .any(|p| (new_level && !p.0.is_empty()) || (new_class && !p.1.is_empty()));
            if !level.is_empty() && !class.is_empty() && new_level != new_class {
                let hedge = if has(&part, "推测 可能 像是 应该 大概") {
                    "可能"
                } else {
                    ""
                };
                part = if new_level {
                    format!("等级{hedge}是{level}级")
                } else {
                    format!("职业{hedge}是{class}")
                };
            }
        }
        heard.push(k);
        if corrected {
            corrections.push(part)
        } else {
            additions.push(part)
        }
    }
    let mut speech = String::new();
    for (label, parts) in [("更正", corrections), ("补充", additions)] {
        if !parts.is_empty() {
            speech.push_str(&format!("{label}，{}。", parts.join("，")));
        }
    }
    (!speech.is_empty()).then_some(speech)
}

#[cfg(test)]
mod tests {
    use super::difference;

    #[test]
    fn review_adds_class_without_repeating_local_level_or_energy() {
        let old = "你现在是34级，头像下方是黄色能量条。职业还要核对技能图标。";
        let answer = "你是 **34级潜行者（盗贼）**：本人头像下方是黄色能量条，技能栏还能看到潜行、匕首攻击等盗贼技能。";
        let spoken = difference("我现在是什么职业？", old, answer).unwrap();
        assert!(spoken.starts_with("补充，职业是潜行者"));
        assert!(!spoken.contains("34") && !spoken.contains("能量条"));
    }

    #[test]
    fn matching_class_level_and_advice_do_not_play_twice() {
        let old = "推测是34级潜行者。建议先单拉一只同级怪。";
        for answer in [
            "你是 **34 级盗贼**。建议单拉同级怪。",
            "你现在是潜行者（盗贼），等级是34级。优先一次只打一只同级怪物。",
            "你是盗贼。",
            "  ",
            old,
        ] {
            assert_eq!(difference("我是什么职业", old, answer), None, "{answer}");
        }
        assert_eq!(
            difference("任务怎么做", "建议先查看任务日志。", "请打开任务面板。"),
            None
        );
    }

    #[test]
    fn only_new_level_and_advice_are_spoken_for_the_same_rogue() {
        let old = "推测是潜行者，因技能栏有“潜行”与“匕首”图标支持。建议优先击杀附近小怪积累经验，避免高难度目标。";
        let answer = "你是 **34级潜行者（盗贼）**：本人头像下方是黄色能量条，技能栏还能看到潜行、剔骨等盗贼技能图标；绿色生命条本身不能证明职业。单人练级建议保持武器毒药，优先潜行起手并逐个击杀，避免同时引到多只怪。";
        let speech = difference(
            "我现在是什么职业？根据资源条和技能栏说明依据，再给一条单人练级建议。",
            old,
            answer,
        )
        .unwrap();
        assert!(speech.starts_with("补充，等级是34级"));
        assert!(speech.contains("武器毒药") && speech.contains("剔骨"));
        assert!(!speech.contains("潜行者") && !speech.contains("盗贼") && !speech.contains('*'));
        assert!(!speech.contains("潜行图标"));
    }

    #[test]
    fn same_observations_can_be_in_different_order() {
        let old = "技能栏有“匕首”与“潜行”图标，结合黄色能量条推测是潜行者。建议先单拉一只同级怪。";
        let same = "你是盗贼。技能栏可见潜行、匕首图标。建议单拉同级怪。";
        assert_eq!(difference("我是什么职业", old, same), None);
        let fresh = "你是盗贼。技能栏能看到潜行、剔骨等技能图标。";
        assert_eq!(
            difference("我是什么职业", old, fresh).as_deref(),
            Some("补充，技能栏还有剔骨图标。")
        );
    }

    #[test]
    fn overlapping_skill_list_is_spoken_once_but_the_new_opener_is_retained() {
        let draft = "推测是潜行者，因技能栏有“潜行”与“匕首”图标支持。建议优先击杀低级怪物刷经验，避免高难度副本消耗资源。";
        let final_text = "你现在是**潜行者（盗贼）**；依据是本人头像框的黄色能量条，以及技能栏中的潜行、近战连击技和终结技图标，绿色生命条本身不能证明职业。单人练级建议保持武器毒药，潜行起手后攒连击点用终结技，尽量逐只击杀，危险时用闪避或消失脱战。";
        let speech =
            difference("我现在是什么职业？给一条单人练级建议。", draft, final_text).unwrap();
        assert!(
            speech.contains("技能栏还有近战连击技和终结技图标"),
            "{speech}"
        );
        assert_eq!(speech.matches("技能栏").count(), 1);
        assert_eq!(speech.matches("潜行").count(), 1);
        assert!(speech.contains("潜行起手后攒连击点用终结技"));
    }

    #[test]
    fn repeated_evidence_and_multiple_icon_phrases_are_merged() {
        let draft = "本人头像下方是黄色能量条，技能栏有潜行和匕首图标。";
        let same = "依据是本人头像框的黄色能量条，以及技能栏中的匕首、潜行图标。";
        assert_eq!(difference("职业判断依据是什么", draft, same), None);
        let more = format!("{same}动作条上有剔骨图标，技能栏中可见潜行、剔骨和背刺图标。");
        assert_eq!(
            difference("职业判断依据是什么", draft, &more).as_deref(),
            Some("补充，技能栏还有剔骨和背刺图标。")
        );
    }

    #[test]
    fn corrections_are_distinct_from_unrelated_additions() {
        for (old, new, expected) in [
            ("推测是34级法师", "你是34级盗贼。", "更正，职业是潜行者。"),
            ("你是34级牧师", "你是35级牧师。", "更正，等级是35级。"),
            ("任务进度2/5", "任务进度为3/5。", "更正，任务进度为3/5。"),
            (
                "建议先向左走",
                "往右走，打开地图。",
                "更正，往右走。补充，打开地图。",
            ),
            ("建议换武器", "不要换武器。", "更正，不要换武器。"),
            ("你是34级", "目标是35级。", "补充，目标是35级。"),
            ("血量30%", "法力40%。", "补充，法力40%。"),
            (
                "建议先撤退",
                "如果敌人很多，先撤退。",
                "补充，如果敌人很多，先撤退。",
            ),
        ] {
            assert_eq!(
                difference("我该怎么做", old, new).as_deref(),
                Some(expected),
                "{old} / {new}"
            );
        }
    }
}
