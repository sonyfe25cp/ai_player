//! Read-only, single-frame evidence for a running game order. A missing
//! reading is unknown. Only the executor can associate it with an action.
use super::capture::{QuestDialog, normalized_lines, ocr_pixels, ratio};
use anyhow::Result;
use azeroth_companion::{
    game::{Counter, Observation},
    model,
};
use image::{RgbaImage, imageops};
use windows::Media::Ocr::OcrEngine;

/// Restrict event detection to centered, unclipped notifications. Exclude
/// the left NPC panel, right tracker, lower chat and action bars. Arbitrary
/// lines in this temporary buffer never become model input.
pub(super) fn notices(engine: &OcrEngine, frame: &RgbaImage) -> Result<String> {
    let (w, h) = frame.dimensions();
    let left = (w / 3).max((h / 2).min(w * 2 / 5));
    let (width, height) = (w - 2 * left, h / 2);
    let crop = imageops::crop_imm(frame, left, h / 16, width, height);
    let scale = (OcrEngine::MaxImageDimension()? as f32 / width.max(height) as f32).min(1.5);
    let width = (width as f32 * scale) as u32;
    let height = (height as f32 * scale) as u32;
    let crop = imageops::resize(&*crop, width, height, imageops::FilterType::Triangle);
    let mut text = String::new();
    for line in ocr_pixels(engine, crop)?.Lines()? {
        let (mut l, mut r) = (width as f32, 0f32);
        let mut clipped = false;
        for word in line.Words()? {
            let rect = word.BoundingRect()?;
            l = l.min(rect.X);
            r = r.max(rect.X + rect.Width);
            clipped |= rect.Y <= 2.0 || rect.Y + rect.Height >= height as f32 - 2.0;
        }
        if !clipped && centered(l, r, width as f32) {
            text.push_str(&line.Text()?.to_string_lossy());
            text.push('\n');
        }
    }
    Ok(text)
}

fn centered(left: f32, right: f32, width: f32) -> bool {
    left > 3.0 && right < width - 3.0 && left < right && (left + right - width).abs() < width / 4.0
}

fn unique<T>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

fn name(text: &str, title: bool) -> Option<String> {
    let valid = text.chars().any(char::is_alphabetic)
        && (2..=if title { 64 } else { 40 }).contains(&text.chars().count())
        && text.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(c, '-' | '·' | '\'' | '’')
                || (title && matches!(c, ':' | '：' | '，' | ',' | '！' | '!' | '?' | '？'))
        })
        && !matches!(
            text,
            "未知"
                | "未知目标"
                | "无目标"
                | "没有目标"
                | "无效的目标"
                | "任务"
                | "任务目标"
                | "完成任务"
                | "任务完成"
                | "任务日志"
                | "目标"
                | "等级"
                | "生命值"
                | "法力值"
                | "questlog"
                | "quests"
        );
    valid.then(|| text.to_owned())
}

fn label(text: &str) -> Option<String> {
    let rows = normalized_lines(text);
    unique(rows.iter().filter_map(|row| name(row, false)))
}

pub(super) fn comparable_target(text: &str) -> Option<String> {
    let candidate = label(text)?;
    let normalized = candidate.replace('嘯', "啸").replace('禦', "御");
    let suffix = ["憎世", "曾世", "增世", "僧世"]
        .into_iter()
        .find_map(|prefix| normalized.strip_prefix(prefix));
    if let Some(suffix) = suffix
        && let Some(known) = azeroth_companion::game::HATECREST
            .iter()
            .find(|name| name.strip_prefix("憎世") == Some(suffix))
    {
        return Some((*known).to_owned());
    }
    Some(candidate)
}

fn counter(row: &str) -> Option<Counter> {
    let (current, total) = ratio(row)?;
    let (before, after) = row.split_once('/')?;
    let prefix = before.trim_end_matches(|c: char| c.is_ascii_digit());
    let suffix = after.trim_start_matches(|c: char| c.is_ascii_digit());
    let objective = match (prefix, suffix) {
        ("" | "-" | "•", name) => name.trim_start_matches([':', '：']),
        (name, "") => name.trim_end_matches([':', '：']),
        _ => return None,
    };
    let objective = ["已击杀", "已杀死", "已消灭", "消灭", "击杀", "杀死"]
        .iter()
        .find_map(|verb| objective.strip_prefix(verb))
        .unwrap_or(objective);
    let objective = objective.strip_suffix("slain").unwrap_or(objective);
    Some(Counter {
        name: name(objective, false)?,
        current: current.into(),
        total: total.into(),
    })
}

fn tracker(text: &str) -> Vec<Counter> {
    let mut counts = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for count in normalized_lines(text).iter().filter_map(|s| counter(s)) {
        if seen.insert(count.name.clone()) {
            counts.push(count);
        } else {
            // The same objective can appear in more than one quest.
            counts.retain(|c| c.name != count.name);
        }
    }
    counts.truncate(12);
    counts
}

fn completed(row: &str) -> Option<String> {
    let row = row.trim_end_matches(['。', '.']);
    let title = [
        "任务完成:",
        "已完成任务:",
        "你完成了任务:",
        "questcompleted:",
        "questcomplete:",
    ]
    .iter()
    .find_map(|p| row.strip_prefix(p))
    .or_else(|| row.strip_prefix("你完成了任务《")?.strip_suffix('》'))
    .or_else(|| row.strip_prefix("任务「")?.strip_suffix("」已完成"))?;
    let title = title
        .strip_prefix('《')
        .and_then(|s| s.strip_suffix('》'))
        .unwrap_or(title);
    name(title, true)
}

fn killed(row: &str) -> Option<String> {
    let row = row.trim_end_matches(['。', '.', '!', '！']);
    let target = [
        "你杀死了",
        "你击杀了",
        "你消灭了",
        "你已击杀:",
        "youhaveslain",
    ]
    .iter()
    .find_map(|p| row.strip_prefix(p))?;
    name(target, false)
}

fn class(text: &str) -> Option<String> {
    let labels = normalized_lines(text);
    unique(labels.iter().filter_map(|s| {
        let value = s
            .strip_prefix("职业：")
            .or_else(|| s.strip_prefix("职业:"))?;
        matches!(
            value,
            "战士"
                | "圣骑士"
                | "猎人"
                | "潜行者"
                | "牧师"
                | "死亡骑士"
                | "萨满祭司"
                | "法师"
                | "术士"
                | "武僧"
                | "德鲁伊"
                | "恶魔猎手"
                | "唤魔师"
        )
        .then(|| value.to_owned())
    }))
}

pub(super) fn observe(
    seq: u64,
    hud: &model::Observation,
    player_level: Option<u8>,
    player_text: &str,
    dialog: Option<&QuestDialog>,
    notices: &str,
) -> Observation {
    let (title, reward_choice) = dialog.map(QuestDialog::summary).unwrap_or_default();
    let rows: Vec<_> = normalized_lines(notices)
        .into_iter()
        .map(|s| s.replace('：', ":"))
        .collect();
    let statuses = || {
        rows.iter()
            .map(|s| s.trim_end_matches(['。', '.', '!', '！']))
    };
    let airborne = unique(statuses().filter_map(|s| match s {
        "飞行中" | "正在飞行中" | "正在搭乘航班" | "inflight" => Some(true),
        "已着陆" | "你已安全着陆" | "航班已抵达" | "youhavelanded" => Some(false),
        _ => None,
    }));
    let resurrect = statuses().any(|s| {
        matches!(
            s,
            "你现在可以复活了"
                | "现在可以复活了"
                | "现在复活？"
                | "现在复活?"
                | "是否现在复活？"
                | "是否现在复活?"
                | "你要现在复活吗？"
                | "你想现在复活吗？"
                | "resurrectnow?"
                | "youcannowresurrect"
        )
    });
    let error = statuses().find(|s| {
        matches!(
            *s,
            "距离太远"
                | "超出射程"
                | "你距离目标太远了"
                | "你必须面对目标"
                | "目标不在视野中"
                | "没有目标"
                | "无效的目标"
                | "法力值不足"
                | "能量不足"
                | "怒气不足"
                | "技能还没有准备好"
                | "无法到达目的地"
                | "你没有足够的钱"
                | "背包已满"
        )
    });
    Observation {
        seq,
        zone: label(&hud.minimap),
        target: label(&hud.target),
        target_health_percent: None,
        target_engaged: false,
        player_in_combat: false,
        player_level,
        class: player_level.and_then(|_| class(player_text)),
        health_percent: None,
        mana_percent: None,
        dead: if resurrect
            || statuses().any(|s| {
                matches!(
                    s,
                    "你已经死亡"
                        | "你已死亡"
                        | "释放灵魂"
                        | "你处于灵魂状态"
                        | "youaredead"
                        | "releasespirit"
                )
            }) {
            Some(true)
        } else if statuses()
            .any(|s| matches!(s, "你已复活" | "你已经复活" | "youhavebeenresurrected"))
        {
            Some(false)
        } else {
            None
        },
        tracker: tracker(&hud.tracker),
        quest_completed: unique(rows.iter().filter_map(|s| completed(s))),
        kill: unique(rows.iter().filter_map(|s| killed(s))),
        resurrect,
        airborne,
        dialog: title.and_then(|s| name(s, true)),
        reward_choice,
        error: error.map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hud() -> model::Observation {
        model::Observation {
            game: model::GAME.into(),
            minimap: "湖 畔 镇".into(),
            target: "黑石勇士".into(),
            tracker:
                "任务：31/40\n悬赏：黑石氏族（完成）\n２ ／ １５ 消灭黑石勇士\n犹勒的爪子：0/1"
                    .into(),
        }
    }

    fn sample(text: &str) -> Observation {
        observe(27, &hud(), Some(22), "职业：法师", None, text)
    }

    #[test]
    fn separates_notifications_from_tracker_and_player() {
        let reading = sample("任务完成：悬赏：黑石氏族\n你击杀了黑石勇士。");
        assert_eq!(reading.seq, 27);
        assert_eq!(reading.zone.as_deref(), Some("湖畔镇"));
        assert_eq!(reading.target.as_deref(), Some("黑石勇士"));
        assert_eq!(reading.player_level, Some(22));
        assert_eq!(reading.class.as_deref(), Some("法师"));
        assert_eq!(reading.quest_completed.as_deref(), Some("悬赏:黑石氏族"));
        assert_eq!(reading.kill.as_deref(), Some("黑石勇士"));
        assert_eq!(reading.tracker.len(), 2);
        assert_eq!(reading.tracker[0].name, "黑石勇士");
        assert_eq!(reading.tracker[0].current, 2);
        assert_eq!(reading.tracker[0].total, 15);
        assert_eq!(reading.tracker[1].name, "犹勒的爪子");
        assert_eq!(
            sample("已完成任务：深林的钟声").quest_completed.as_deref(),
            Some("深林的钟声")
        );
        assert!(
            observe(28, &hud(), None, "职业：法师", None, "")
                .class
                .is_none()
        );
        assert!(sample("").quest_completed.is_none());
    }

    #[test]
    fn rejects_ambiguous_counters_chat_and_unrelated_panel_text() {
        for text in [
            "任务：31/40",
            "1/2",
            "黑石勇士 16/15",
            "0/0 黑石勇士",
            "1/2 1/2 黑石勇士",
            "2/15 黑石勇士\n3/15 黑石勇士",
            "2/15 黑石勇士（队友甲）",
            "玩家说：黑石勇士 2/15",
            "任务日志 31/40",
        ] {
            assert!(tracker(text).is_empty(), "{text}");
        }
        for text in [
            "完成任务\n任务完成\n任务目标\n接受\n可交任务\n满级奖励\n复活",
            "玩家说：任务完成：深林的钟声\n团队：你击杀了黑石勇士\n某人说：已着陆",
            "任务完成：甲任务\n任务完成：乙任务\n你击杀了石头人\n你击杀了精英怪",
            "目标已死亡\n已获得经验值\n我要搭乘航班\n飞行地图\n无法复活\n未着陆",
        ] {
            let reading = sample(text);
            assert_eq!(reading.quest_completed, None, "{text}");
            assert_eq!(reading.kill, None, "{text}");
            assert_eq!(reading.airborne, None, "{text}");
            assert_eq!(reading.error, None, "{text}");
            assert!(!reading.resurrect);
        }
        assert_eq!(label("石头人\n精英怪"), None);
        assert_eq!(class("法师\n资源：法力值"), None);
        assert_eq!(tracker("已杀死黑石勇士：3/15")[0].name, "黑石勇士");
        assert_eq!(tracker("Kobold Vermin slain: 2/10")[0].name, "koboldvermin");
    }

    #[test]
    fn only_explicit_status_and_unclipped_centered_messages_count() {
        assert!(centered(240.0, 360.0, 600.0));
        assert!(!centered(0.0, 590.0, 600.0));
        assert!(!centered(10.0, 80.0, 600.0));
        assert!(sample("你现在可以复活了！").resurrect);
        assert_eq!(sample("飞行中").airborne, Some(true));
        assert_eq!(sample("你已安全着陆").airborne, Some(false));
        assert_eq!(sample("飞行中\n已着陆").airborne, None);
        assert_eq!(sample("距离太远！").error.as_deref(), Some("距离太远"));
        assert_eq!(sample("距离太远！聊天：任意文本").error, None);
    }
}
