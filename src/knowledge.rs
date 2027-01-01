//! Offline, versioned game packs. A pack is data only: never download a URL
//! or evaluate pack text. A bad replacement leaves the previous layer intact.
use crate::model::{Evidence, GAME, Kind, Observation, REVISION, Recognition};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, RwLock, RwLockReadGuard},
};

#[derive(Clone, Debug, Serialize)]
pub struct GameInfo {
    pub game: String,
    pub name: String,
    /// Game edition/build, distinct from the revision of the recognition data.
    pub version: String,
    pub revision: String,
    pub source: String,
}

/// Knowledge matching never asserts that a pack is the installed game build.
/// These are the pack's own declared edition and revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    Matched,
    Ambiguous,
    NoMatch,
    UnknownGame,
    VersionMismatch,
    RevisionMismatch,
}

/// Explicit local disclosure only. Model and memory paths always use Safe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disclosure {
    Safe,
    IncludeSpoilers,
    SpoilersOnly,
}

impl Disclosure {
    fn permits(self, spoiler: bool) -> bool {
        match self {
            Self::Safe => !spoiler,
            Self::IncludeSpoilers => true,
            Self::SpoilersOnly => spoiler,
        }
    }
}

/// Recognize explicit local spoiler requests without treating ordinary words
/// such as "不要剧透" as a request to reveal anything.
pub fn spoiler_query(text: &str) -> Option<&str> {
    let text = text.trim();
    for prefix in [
        "剧透：",
        "剧透:",
        "剧透一下",
        "剧透 ",
        "spoiler:",
        "Spoiler:",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return Some(rest.trim_start_matches([' ', '：', ':']).trim());
        }
    }
    (text == "剧透").then_some("")
}

#[derive(Clone, Debug, Serialize)]
pub struct SearchReport {
    pub game: String,
    pub expected_version: Option<String>,
    pub expected_revision: Option<String>,
    pub pack: Option<GameInfo>,
    pub status: SearchStatus,
    pub disclosure: Disclosure,
    pub matches: Vec<Evidence>,
}

/// A deterministic record of retrieved material, not proof of a model's
/// factual claim. Only safe pack results can become model-turn citations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Citation {
    pub game: String,
    pub version: String,
    pub revision: String,
    pub id: String,
    pub name: String,
    pub source: String,
}

impl SearchReport {
    pub fn citations(&self) -> Vec<Citation> {
        let Some(pack) = self
            .pack
            .as_ref()
            .filter(|_| self.disclosure == Disclosure::Safe)
        else {
            return Vec::new();
        };
        self.matches
            .iter()
            .map(|item| Citation {
                game: pack.game.clone(),
                version: pack.version.clone(),
                revision: pack.revision.clone(),
                id: item.id.clone(),
                name: item.name.clone(),
                source: item.source.clone(),
            })
            .collect()
    }
}

/// A turn keeps its own immutable pack reference. Reloading the registry
/// cannot silently combine a different edition/revision with an old result.
#[derive(Clone)]
pub struct KnowledgeScope {
    game: String,
    pack: Option<Arc<Pack>>,
}

impl KnowledgeScope {
    pub(crate) fn game(&self) -> &str {
        &self.game
    }

    pub fn info(&self) -> Option<&GameInfo> {
        self.pack.as_ref().map(|p| &p.info)
    }

    /// Recognition uses the same pinned immutable pack as knowledge lookup.
    /// It never reads the current registry again or accepts a different game.
    pub(crate) fn recognize_observation(&self, observation: &Observation) -> Option<Recognition> {
        if observation.game != self.game || !observation.bounded() {
            return None;
        }
        self.pack.as_ref().map(|pack| pack.recognize(observation))
    }

    pub fn search(&self, query: &str, limit: usize) -> SearchReport {
        self.search_expected(query, limit, None, None)
    }

    /// A conservative fallback for a single misheard character in a quest title.
    /// Only use after a literal search. Never expose hidden entries or break ties.
    pub fn spoken_quest(&self, question: &str) -> Option<&Evidence> {
        let query = normalize(question).chars().collect::<Vec<_>>();
        let mut candidates = self.pack.as_ref()?.records.iter().filter(|record| {
            if record.spoiler || record.evidence.kind != Kind::Quest {
                return false;
            }
            let title = normalize(&record.evidence.name).chars().collect::<Vec<_>>();
            title.len() >= 4
                && query.windows(title.len()).any(|part| {
                    part.iter()
                        .zip(&title)
                        .filter(|(a, b)| a != b)
                        .take(2)
                        .count()
                        == 1
                })
        });
        let only = candidates.next()?;
        candidates.next().is_none().then_some(&only.evidence)
    }

    pub fn search_expected(
        &self,
        query: &str,
        limit: usize,
        expected_version: Option<&str>,
        expected_revision: Option<&str>,
    ) -> SearchReport {
        self.search_local(
            query,
            limit,
            expected_version,
            expected_revision,
            Disclosure::Safe,
        )
    }

    /// Call only for an explicitly authorized local display or loopback query.
    pub fn search_local(
        &self,
        query: &str,
        limit: usize,
        expected_version: Option<&str>,
        expected_revision: Option<&str>,
        disclosure: Disclosure,
    ) -> SearchReport {
        let mut report = SearchReport {
            game: self.game.clone(),
            expected_version: expected_version.map(str::to_owned),
            expected_revision: expected_revision.map(str::to_owned),
            pack: self.info().cloned(),
            status: SearchStatus::UnknownGame,
            disclosure,
            matches: Vec::new(),
        };
        let Some(pack) = self.pack.as_ref() else {
            return report;
        };
        if expected_version.is_some_and(|v| v != pack.info.version) {
            report.status = SearchStatus::VersionMismatch;
            return report;
        }
        if expected_revision.is_some_and(|r| r != pack.info.revision) {
            report.status = SearchStatus::RevisionMismatch;
            return report;
        }
        if limit == 0 {
            report.status = SearchStatus::NoMatch;
            return report;
        }
        // Inspect the first two even with limit=1 so a same-name tie cannot
        // masquerade as a uniquely identified quest or NPC. Explicit IDs win.
        let mut matches = pack.search_filtered(query, limit.max(2), disclosure);
        let ambiguous = pack
            .record(query.trim())
            .is_none_or(|r| !disclosure.permits(r.spoiler))
            && matches.first().is_some_and(|first| {
                let normalized = normalize(query);
                let exact_alias_count = pack
                    .records
                    .iter()
                    .filter(|r| disclosure.permits(r.spoiler) && r.labels.contains(&normalized))
                    .take(2)
                    .count();
                exact_alias_count > 1
                    || matches
                        .get(1)
                        .is_some_and(|second| normalize(&first.name) == normalize(&second.name))
            });
        report.status = if ambiguous {
            SearchStatus::Ambiguous
        } else if matches.is_empty() {
            SearchStatus::NoMatch
        } else {
            SearchStatus::Matched
        };
        matches.truncate(limit.min(16));
        report.matches = matches;
        report
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    game: String,
    name: String,
    version: String,
    revision: String,
    source: String,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    kind: Kind,
    name: String,
    hint: String,
    // Compatibility for legacy entries where hint is already a complete
    // coaching message. New packs can use hint for facts and advice for steps.
    fact: Option<String>,
    source: Option<String>,
    map_id: Option<String>,
    advice: Option<String>,
    #[serde(default)]
    spoiler: bool,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    keywords: Vec<String>,
}

struct Record {
    evidence: Evidence,
    fact: Option<String>,
    normalized_fact: String,
    labels: Vec<String>,
    keywords: Vec<String>,
    map_id: Option<String>,
    advice: Option<String>,
    spoiler: bool,
}

struct Pack {
    info: GameInfo,
    records: Vec<Record>,
    by_id: HashMap<String, usize>,
}

fn normalize(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter(|value| value.is_alphanumeric())
        .collect()
}

fn label(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.trim() == value
        && value.chars().count() <= max
        && !value.chars().any(char::is_control)
}

fn source_link(value: &str) -> bool {
    label(value, 1024)
        && reqwest::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "https" | "http")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

impl Pack {
    fn compile(doc: Document) -> Result<Self> {
        ensure!(
            doc.game.len() <= 64
                && doc.game.starts_with(|c: char| c.is_ascii_alphanumeric())
                && doc.game.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'_')),
            "game 应为 1 至 64 位小写英文、数字、连字符或下划线，首位须为字母或数字"
        );
        ensure!(
            label(&doc.name, 64) && label(&doc.version, 64) && label(&doc.revision, 96),
            "游戏名、版本或词表修订号无效"
        );
        ensure!(source_link(&doc.source), "来源须为有效的 HTTP(S) 地址");
        ensure!(
            (1..=10000).contains(&doc.entries.len()),
            "条目数应在 1 至 10000 之间"
        );
        let mut by_id = HashMap::new();
        let mut records = Vec::with_capacity(doc.entries.len());
        for (index, entry) in doc.entries.into_iter().enumerate() {
            let line = index + 1;
            ensure!(
                label(&entry.id, 96) && by_id.insert(entry.id.clone(), index).is_none(),
                "第 {line} 条 ID 无效或重复"
            );
            ensure!(
                label(&entry.name, 96)
                    && !normalize(&entry.name).is_empty()
                    && label(&entry.hint, 600)
                    && entry.fact.as_deref().is_none_or(|v| label(v, 600))
                    && !(entry.fact.is_some() && entry.advice.is_some())
                    && entry.advice.as_deref().is_none_or(|v| label(v, 600))
                    && entry.source.as_deref().is_none_or(source_link),
                "第 {line} 条的名称、内容或来源无效"
            );
            ensure!(
                entry.aliases.len() <= 32
                    && entry.keywords.len() <= 32
                    && entry
                        .aliases
                        .iter()
                        .chain(&entry.keywords)
                        .all(|v| label(v, 96) && !normalize(v).is_empty()),
                "第 {line} 条的别名或关键词无效"
            );
            // A labeled spoiler is a separate search-only topic, never a
            // location/quest/NPC target that the recognition path could reveal.
            ensure!(
                !entry.spoiler || entry.kind == Kind::Topic,
                "第 {line} 条剧透资料必须为独立 topic"
            );
            let labels = std::iter::once(&entry.name)
                .chain(&entry.aliases)
                .map(|s| normalize(s))
                .collect();
            records.push(Record {
                labels,
                normalized_fact: normalize(entry.fact.as_deref().unwrap_or(&entry.hint)),
                fact: entry.fact,
                keywords: entry.keywords.iter().map(|s| normalize(s)).collect(),
                advice: entry.advice,
                spoiler: entry.spoiler,
                map_id: entry.map_id,
                evidence: Evidence {
                    id: entry.id,
                    kind: entry.kind,
                    name: entry.name,
                    hint: entry.hint,
                    source: entry.source.unwrap_or_else(|| doc.source.clone()),
                },
            });
        }
        for item in &records {
            if let Some(parent) = &item.map_id {
                ensure!(
                    matches!(item.evidence.kind, Kind::Zone | Kind::Instance)
                        && by_id.get(parent).is_some_and(|&i| {
                            matches!(records[i].evidence.kind, Kind::Zone | Kind::Instance)
                                && records[i].map_id.is_none()
                        }),
                    "{} 的 map_id 必须指向本包内的顶层地图",
                    item.evidence.id
                );
            }
        }
        Ok(Self {
            info: GameInfo {
                game: doc.game,
                name: doc.name,
                version: doc.version,
                revision: doc.revision,
                source: doc.source,
            },
            records,
            by_id,
        })
    }

    fn from_file(path: &Path) -> Result<Self> {
        const MAX_BYTES: u64 = 4 * 1024 * 1024;
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_BYTES, "文件超过 4 MiB");
        // Windows PowerShell 5's UTF-8 output includes a BOM.
        let doc: Document = serde_json::from_slice(
            bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
        )
        .map_err(|e| anyhow::anyhow!("JSON 格式有误，第 {} 行第 {} 列", e.line(), e.column()))?;
        ensure!(
            path.file_stem().and_then(|s| s.to_str()) == Some(&doc.game),
            "文件名须为 <game>.json"
        );
        Self::compile(doc)
    }

    fn record(&self, id: &str) -> Option<&Record> {
        self.by_id.get(id).map(|&index| &self.records[index])
    }

    fn recognize(&self, observation: &Observation) -> Recognition {
        let minimap = normalize(&observation.minimap);
        let tracker = normalize(&observation.tracker);
        let target = normalize(&observation.target);
        // A short place name may be part of a different, longer location
        // (暴风城监狱 vs 暴风城). Filter by span, not just by string length:
        // two separate place labels still need ambiguity handling.
        let regions = [minimap, tracker, target];
        let mut spans = Vec::new();
        for (index, item) in self.records.iter().enumerate() {
            let region = match item.evidence.kind {
                Kind::Zone | Kind::Instance => 0,
                Kind::Quest => 1,
                Kind::Npc | Kind::Monster => 2,
                Kind::Topic => continue,
            };
            for term in &item.labels {
                for (offset, _) in regions[region].match_indices(term).take(32) {
                    spans.push((region, offset, Reverse(offset + term.len()), index));
                }
            }
        }
        spans.sort_unstable();
        let mut covered = [0; 3];
        let mut matched = vec![false; self.records.len()];
        for (region, _, Reverse(end), index) in spans {
            if end > covered[region] {
                matched[index] = true;
                covered[region] = end;
            }
        }
        let matches = self
            .records
            .iter()
            .zip(matched)
            .filter(|(_, yes)| *yes)
            .map(|(item, _)| item.evidence.clone())
            .collect();
        Recognition {
            revision: self.info.revision.clone(),
            matches,
        }
    }

    fn search(&self, query: &str, limit: usize) -> Vec<Evidence> {
        self.search_filtered(query, limit, Disclosure::Safe)
    }

    fn search_filtered(&self, query: &str, limit: usize, disclosure: Disclosure) -> Vec<Evidence> {
        let raw = query.trim();
        if limit == 0
            || raw.is_empty()
            || raw.len() > 8192
            || self
                .record(raw)
                .is_some_and(|record| !disclosure.permits(record.spoiler))
        {
            return vec![];
        }
        let query = normalize(raw);
        if query.is_empty() {
            return vec![];
        }
        let advice = ![
            "别给建议",
            "不需要建议",
            "不要建议",
            "不用建议",
            "不要攻略",
            "不用攻略",
        ]
        .iter()
        .any(|phrase| query.contains(phrase))
            && [
                "建议",
                "攻略",
                "怎么",
                "如何",
                "下一步",
                "路线",
                "能进",
                "几级",
                "准入",
                "集合石",
                "等级要求",
                "howto",
                "tips",
            ]
            .iter()
            .any(|intent| query.contains(intent));
        let partial = query.chars().nth(1).is_some();
        let mut ranked = Vec::new();
        for item in &self.records {
            if !disclosure.permits(item.spoiler) {
                continue;
            }
            // A precise identifier or title beats a mention in another entry.
            // Keyword matches never introduce additional OCR candidates.
            let mut score = if raw == item.evidence.id { 1000 } else { 0 };
            for (index, term) in item.labels.iter().enumerate() {
                if query == *term {
                    score = score.max(if index == 0 { 950 } else { 900 });
                } else if query.contains(term) {
                    score = score.max(700 + term.chars().count().min(96));
                }
            }
            for term in &item.keywords {
                if query.contains(term) {
                    score = score.max(500 + term.chars().count().min(96));
                }
            }
            if score == 0 && partial {
                if item.labels.iter().any(|term| term.contains(&query)) {
                    score = 300;
                } else if item.normalized_fact.contains(&query) {
                    score = 100;
                }
            }
            if score != 0 {
                let intent = match item.evidence.kind {
                    Kind::Quest => query.contains("任务"),
                    Kind::Npc | Kind::Monster => query.contains("是谁") || query.contains("在哪"),
                    Kind::Instance => query.contains("副本") || query.contains("集合石"),
                    Kind::Topic => query.contains("配方") || query.contains("技能"),
                    Kind::Zone => query.contains("地图"),
                };
                ranked.push((score + usize::from(intent) * 15, item));
            }
        }
        ranked.sort_by_key(|(score, _)| Reverse(*score));
        // IDs are unique in a pack. Do not collapse different same-name
        // entries merely because they share a source URL.
        ranked
            .into_iter()
            .take(limit.min(16))
            .map(|(_, item)| {
                let mut found = item.evidence.clone();
                if advice && let Some(step) = &item.advice {
                    found.hint.push(' ');
                    found.hint.push_str(step);
                } else if !advice && let Some(fact) = &item.fact {
                    found.hint.clone_from(fact);
                }
                found
            })
            .collect()
    }
}

#[derive(Default)]
struct Catalog {
    packs: BTreeMap<String, Arc<Pack>>,
    diagnostics: Vec<String>,
}

impl Catalog {
    fn load(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut catalog = Self::default();
        let builtin = Pack::compile(Document {
            game: GAME.into(),
            name: "魔兽世界：无限".into(),
            version: "国服 1.60.1.71542".into(),
            revision: REVISION.into(),
            source: "https://wuxianwow.com/".into(),
            entries: serde_json::from_str(include_str!("../data/forever.json"))
                .expect("valid embedded game entries"),
        })
        .expect("valid embedded game pack");
        catalog.packs.insert(GAME.into(), Arc::new(builtin));
        for dir in dirs {
            if let Err(error) = catalog.add_directory(&dir) {
                catalog
                    .diagnostics
                    .push(format!("{}：{error}", dir.display()));
            }
        }
        catalog
    }

    fn add_directory(&mut self, dir: &Path) -> Result<()> {
        let files = match fs::read_dir(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            other => other.context("无法读取知识包目录")?,
        };
        for file in files {
            let file = file?;
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "json") || !file.file_type()?.is_file() {
                continue;
            }
            match Pack::from_file(&path) {
                Ok(pack) => {
                    self.packs.insert(pack.info.game.clone(), Arc::new(pack));
                }
                Err(err) => self.diagnostics.push(format!("{}：{err}", path.display())),
            }
        }
        Ok(())
    }
}

/// The portable installation is the first layer. A user pack with the same
/// game id replaces it as a unit, so two different builds cannot be mixed.
pub fn directories() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        paths.push(dir.join("knowledge"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let dir = PathBuf::from(local).join("Xideng").join("knowledge");
        if !paths.contains(&dir) {
            paths.push(dir);
        }
    }
    paths
}

static CATALOG: LazyLock<RwLock<Catalog>> = LazyLock::new(|| {
    // Unit tests use their own directories and never read installed user packs.
    let dirs = if cfg!(test) {
        Vec::new()
    } else {
        directories()
    };
    RwLock::new(Catalog::load(dirs))
});

fn catalog() -> RwLockReadGuard<'static, Catalog> {
    CATALOG.read().unwrap_or_else(|e| e.into_inner())
}

pub fn reload() -> Vec<String> {
    let next = Catalog::load(directories());
    let errors = next.diagnostics.clone();
    *CATALOG.write().unwrap_or_else(|e| e.into_inner()) = next;
    errors
}

pub fn diagnostics() -> Vec<String> {
    catalog().diagnostics.clone()
}

pub fn games() -> Vec<GameInfo> {
    catalog().packs.values().map(|p| p.info.clone()).collect()
}

pub fn supports(game: &str) -> bool {
    catalog().packs.contains_key(game)
}

pub fn revision(game: &str) -> Option<String> {
    Some(catalog().packs.get(game)?.info.revision.clone())
}

pub fn get(game: &str, id: &str) -> Option<Evidence> {
    let catalog = catalog();
    let record = catalog.packs.get(game)?.record(id)?;
    (!record.spoiler).then(|| record.evidence.clone())
}

/// Resolve a subzone to its parent, keeping towns from causing map-change events.
pub fn map_id(game: &str, place_id: &str) -> Option<String> {
    let catalog = catalog();
    let place = catalog.packs.get(game)?.record(place_id)?;
    matches!(place.evidence.kind, Kind::Zone | Kind::Instance)
        .then(|| place.map_id.as_deref().unwrap_or(place_id).to_owned())
}

/// Canonical names mentioned by the player. Only literal titles or aliases
/// count. A hit in an answer, keyword or description cannot create a memory.
pub fn mentions(game: &str, text: &str) -> Vec<String> {
    let catalog = catalog();
    let Some(pack) = catalog.packs.get(game) else {
        return Vec::new();
    };
    let text = normalize(text);
    let mut names = Vec::new();
    for record in &pack.records {
        if record.spoiler {
            continue;
        }
        for term in &record.labels {
            if term.chars().count() < 2 {
                continue;
            }
            if let Some(start) = text.find(term) {
                names.push((start, std::cmp::Reverse(term.len()), &record.evidence.name));
            }
        }
    }
    names.sort_unstable();
    let mut result = Vec::new();
    let mut end = 0;
    for (start, std::cmp::Reverse(len), name) in names {
        if start >= end && !result.contains(name) {
            result.push(name.clone());
            end = start + len;
            if result.len() == 3 {
                break;
            }
        }
    }
    result
}

/// Match a planned town or a named region against a confirmed parent map.
/// This is context for a follow-up, never proof the goal has been completed.
pub fn related_place(game: &str, text: &str, zone: &str) -> Option<String> {
    let names = mentions(game, text);
    let catalog = catalog();
    let pack = catalog.packs.get(game)?;
    let mut matches = pack
        .records
        .iter()
        .filter(|record| matches!(record.evidence.kind, Kind::Zone | Kind::Instance))
        .filter(|record| names.contains(&record.evidence.name))
        .filter(|record| {
            let parent = record
                .map_id
                .as_deref()
                .and_then(|id| pack.record(id))
                .unwrap_or(record);
            parent.evidence.name == zone
        })
        .collect::<Vec<_>>();
    matches.sort_by_key(|record| Reverse(record.evidence.name.len()));
    Some(matches.first()?.evidence.name.clone())
}

/// Capture the current catalog entry once for a full request/turn.
pub fn scope(game: &str) -> KnowledgeScope {
    KnowledgeScope {
        game: game.to_owned(),
        pack: catalog().packs.get(game).cloned(),
    }
}

/// Capture all available pack references under a single registry read.
pub(crate) fn scopes() -> Vec<KnowledgeScope> {
    catalog()
        .packs
        .iter()
        .map(|(game, pack)| KnowledgeScope {
            game: game.clone(),
            pack: Some(pack.clone()),
        })
        .collect()
}

/// Return up to 16 ranked results. Unknown games never fall back to WoW.
pub fn search(game: &str, query: &str, limit: usize) -> Vec<Evidence> {
    catalog()
        .packs
        .get(game)
        .map(|pack| pack.search(query, limit))
        .unwrap_or_default()
}

pub(crate) fn recognize(observation: &Observation) -> Recognition {
    crate::adapter::ReadOnlyAdapter::for_game(&observation.game).recognize_or_empty(observation)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../data/examples/cloud-harbor.json");

    fn example() -> Document {
        serde_json::from_str(EXAMPLE).unwrap()
    }

    #[test]
    fn builtin_is_searchable_without_a_server_and_maps_towns_to_zones() {
        assert_eq!(revision(GAME).as_deref(), Some(REVISION));
        assert_eq!(get(GAME, "zone:redridge").unwrap().name, "赤脊山");
        for id in [
            "zone:redridge",
            "zone:lakeshire",
            "zone:stonewatch",
            "zone:three-corners",
        ] {
            assert_eq!(map_id(GAME, id).as_deref(), Some("zone:redridge"));
        }
        assert_eq!(
            map_id(GAME, "zone:northshire").as_deref(),
            Some("zone:elwynn")
        );
        assert!(map_id(GAME, "npc:howe").is_none());
        let fact = &search(GAME, "黑石勇士", 1)[0];
        assert_eq!(fact.id, "monster:blackrock-champion");
        assert!(!fact.hint.contains("拉落单"));
        assert!(search(GAME, "黑石勇士怎么打", 1)[0].hint.contains("拉落单"));
        assert!(
            !search(GAME, "黑石勇士不要建议", 1)[0]
                .hint
                .contains("拉落单")
        );
        assert_eq!(search(GAME, "要交几颗午夜宝珠？", 1)[0].id, "quest:115");
        assert_eq!(
            search(GAME, "如何完成 Blackrock Bounty？", 2)[0].id,
            "quest:128"
        );
        assert_eq!(search(GAME, "quest:7", 1)[0].name, "剿灭狗头人");
        for q in ["", "。。。", "潮汐表", "接下来要做什么"] {
            assert!(search(GAME, q, 3).is_empty());
        }
        assert!(search(GAME, "黑石勇士", 0).is_empty());
    }

    #[test]
    fn expanded_pack_keeps_long_place_names_and_level_queries_unambiguous() {
        let observe = |map: &str| {
            recognize(&Observation {
                game: GAME.into(),
                minimap: map.into(),
                tracker: "".into(),
                target: "".into(),
            })
            .matches
            .into_iter()
            .map(|m| m.name)
            .collect::<Vec<_>>()
        };
        for (label, expected) in [
            ("暴风城监狱", "暴风城监狱"),
            ("Stormwind Stockade", "暴风城监狱"),
            ("挖掘场：湿地", "挖掘场：湿地"),
            ("铁炉堡大门", "铁炉堡大门"),
            ("忧伤湿地", "忧伤湿地"),
        ] {
            assert_eq!(observe(label), [expected]);
        }
        assert_eq!(observe("暴风城 暴风城监狱").len(), 2);
        assert!(related_place(GAME, "我想去暴风城监狱", "暴风城").is_none());
        assert_eq!(
            related_place(GAME, "我想去铁炉堡大门", "丹莫罗").as_deref(),
            Some("铁炉堡大门")
        );
        assert!(
            search(GAME, "暴风城监狱几级能进？", 1)[0]
                .hint
                .contains("15 级")
        );
        assert!(search(GAME, "暴风城监狱的故事", 1)[0].hint.contains("暴动"));
        assert!(
            !search(GAME, "暴风城监狱的故事", 1)[0]
                .hint
                .contains("准入等级")
        );
        assert_eq!(search(GAME, "瑟格拉黑棘是谁", 1)[0].kind, Kind::Npc);
        assert_eq!(search(GAME, "瑟格拉黑棘任务", 1)[0].kind, Kind::Quest);
    }

    #[test]
    fn pack_covers_both_factions_and_keeps_profession_facts_out_of_ocr() {
        for (query, needle) in [
            ("奥格瑞玛", "奥格瑞玛"),
            ("泽风岛", "申达尔村"),
            ("暴风城", "暴风城"),
            ("香辣狼肉要什么材料", "多汁狼肉"),
            ("冲锋为什么用不了", "战斗"),
            ("怎么露营", "营火"),
            ("能学几个专业", "两种主要专业"),
            ("卖错了怎么办", "购回"),
        ] {
            let found = search(GAME, query, 1);
            assert!(
                !found.is_empty() && found[0].hint.contains(needle),
                "{query} {found:?}"
            );
        }
        let result = recognize(&Observation {
            game: GAME.into(),
            minimap: "冲锋".into(),
            tracker: "香辣狼肉".into(),
            target: "盾击".into(),
        });
        assert!(result.matches.is_empty());
    }

    #[test]
    fn unknown_games_cannot_retrieve_or_recognize_wow_records() {
        let observation = Observation {
            game: "missing-game".into(),
            minimap: "湖畔镇".into(),
            tracker: "悬赏黑石氏族".into(),
            target: "黑石勇士".into(),
        };
        assert!(!observation.valid());
        assert!(recognize(&observation).matches.is_empty());
        assert!(search(&observation.game, &observation.minimap, 4).is_empty());
        assert!(revision(&observation.game).is_none());
    }

    #[test]
    fn read_only_adapter_uses_generic_pack_without_wow_capabilities_and_pins_recognition() {
        use crate::adapter::{AdapterError, AdapterKind, Capability, ReadOnlyAdapter};
        let scope = |doc: Document| KnowledgeScope {
            game: doc.game.clone(),
            pack: Some(Arc::new(Pack::compile(doc).unwrap())),
        };
        let old = ReadOnlyAdapter::from_scope(scope(example()));
        let mut replacement = example();
        replacement.version = "demo-2.0".into();
        replacement.revision = "cloud-harbor-v2".into();
        let new = ReadOnlyAdapter::from_scope(scope(replacement));
        let descriptor = old.descriptor();
        assert_eq!(descriptor.kind, AdapterKind::GenericPack);
        assert!(
            descriptor
                .capabilities
                .contains(&Capability::OcrEntityMatching)
        );
        assert!(!descriptor.capabilities.contains(&Capability::WowHudLayout));
        assert!(
            !descriptor
                .capabilities
                .contains(&Capability::ConfirmedMapLevelTimeline)
        );
        assert!(!descriptor.input_dispatch && !descriptor.installed_client_verified);
        let observation = Observation {
            game: "cloud-harbor".into(),
            minimap: "Old Pier".into(),
            tracker: "点亮灯塔".into(),
            target: "守塔人".into(),
        };
        let previous = old
            .recognize_ocr(&observation, Some("demo-1.0"), Some("cloud-harbor-v1"))
            .unwrap();
        assert_eq!(previous.revision, "cloud-harbor-v1");
        assert!(
            previous
                .matches
                .iter()
                .all(|m| m.id == "zone:pier" || m.id == "quest:lantern" || m.id == "npc:keeper")
        );
        assert_eq!(previous.matches.len(), 3);
        assert_eq!(
            new.recognize_ocr(&observation, None, None)
                .unwrap()
                .revision,
            "cloud-harbor-v2"
        );
        assert!(matches!(
            old.recognize_ocr(&observation, None, Some("cloud-harbor-v2")),
            Err(AdapterError::RevisionMismatch)
        ));
        assert_eq!(
            old.search("点亮灯塔", 1).unwrap().pack.unwrap().revision,
            "cloud-harbor-v1"
        );
        assert_eq!(
            new.search("点亮灯塔", 1).unwrap().pack.unwrap().revision,
            "cloud-harbor-v2"
        );
    }

    #[test]
    fn second_game_separates_ocr_facts_search_only_topics_and_requested_advice() {
        let pack = Pack::compile(example()).unwrap();
        let result = pack.recognize(&Observation {
            game: "cloud-harbor".into(),
            minimap: "Old Pier 潮汐表 守塔人".into(),
            tracker: "点 亮 灯 塔 1/3 潮汐表".into(),
            target: "潮汐表 灯油".into(),
        });
        assert_eq!(result.revision, "cloud-harbor-v1");
        assert_eq!(result.matches.len(), 2);
        assert_eq!(result.matches[0].id, "zone:pier");
        assert_eq!(result.matches[1].id, "quest:lantern");
        let observed = serde_json::to_string(&result.entities()).unwrap();
        assert!(observed.contains("旧码头"));
        assert!(!observed.contains("灯油") && !observed.contains("source"));
        let fact = &pack.search("点亮灯塔", 1)[0];
        assert_eq!(fact.hint, "守塔人收集三瓶灯油。");
        assert!(fact.source.ends_with("/lantern"));
        let instructions = &pack.search("灯油怎么找", 1)[0];
        assert!(instructions.hint.contains("先去旧码头"));
        let tide = &pack.search("查一下涨潮时间", 2)[0];
        assert_eq!(tide.kind, Kind::Topic);
        assert_eq!(tide.source, pack.info.source);
        assert!(pack.search("赤脊山", 2).is_empty());
    }

    #[test]
    fn directory_layers_load_at_runtime_and_invalid_updates_preserve_valid_packs() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let root = std::env::temp_dir().join(format!(
            "xideng-packs-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        let user = root.join("user");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&user).unwrap();
        let portable = root.join("cloud-harbor.json");
        let replacement = user.join("cloud-harbor.json");
        fs::write(&portable, format!("\u{feff}{EXAMPLE}")).unwrap();
        fs::write(&replacement, EXAMPLE.replace("demo-1.0", "demo-2.0")).unwrap();
        let load = || Catalog::load([root.clone(), user.clone()]);
        let catalog = load();
        assert_eq!(catalog.packs.len(), 2);
        assert!(catalog.diagnostics.is_empty());
        assert_eq!(catalog.packs["cloud-harbor"].info.version, "demo-2.0");
        fs::write(&replacement, EXAMPLE.replace("cloud-harbor", "wrong-id")).unwrap();
        let catalog = load();
        assert_eq!(catalog.packs["cloud-harbor"].info.version, "demo-1.0");
        assert_eq!(catalog.diagnostics.len(), 1);
        fs::write(&replacement, "{").unwrap();
        assert_eq!(load().diagnostics.len(), 1);
        fs::remove_file(replacement).unwrap();
        fs::remove_file(portable).unwrap();
        fs::remove_dir(user).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn labeled_plot_details_are_outside_default_recognition_memory_and_queries() {
        let scope = super::scope(GAME);
        let visible = scope.search("洛克莫丹", 4);
        assert_eq!(visible.disclosure, Disclosure::Safe);
        let safe_wire = serde_json::to_string(&visible).unwrap();
        for secret in ["story:loch-modan", "秘密会面的地方", "洛克莫丹历史细节"] {
            assert!(!safe_wire.contains(secret));
            assert!(
                search(GAME, secret, 4)
                    .iter()
                    .all(|e| !e.id.starts_with("story:"))
            );
        }
        assert!(get(GAME, "story:loch-modan").is_none());
        assert!(!mentions(GAME, "洛克莫丹历史细节").contains(&"洛克莫丹历史细节".to_string()));
        let result = recognize(&Observation {
            game: GAME.into(),
            minimap: "洛克莫丹".into(),
            tracker: "洛克莫丹历史细节".into(),
            target: "洛克莫丹历史细节".into(),
        });
        assert!(result.matches.iter().all(|e| !e.hint.contains("秘密会面")));
        let reveal = scope.search_local(
            "洛克莫丹",
            4,
            Some("国服 1.60.1.71542"),
            Some(REVISION),
            Disclosure::SpoilersOnly,
        );
        assert_eq!(reveal.matches.len(), 1);
        assert_eq!(reveal.matches[0].id, "story:loch-modan");
        assert!(reveal.matches[0].hint.contains("秘密会面"));
        assert_eq!(reveal.matches[0].source, "https://wuxianwow.com/atlas/1432");
        assert!(
            scope
                .search_local(
                    "洛克莫丹",
                    4,
                    None,
                    Some("wrong"),
                    Disclosure::IncludeSpoilers
                )
                .matches
                .is_empty()
        );
        let demo = Pack::compile(example()).unwrap();
        assert!(demo.search("灯塔结局", 4).is_empty());
        assert!(
            demo.search_filtered("灯塔结局", 4, Disclosure::SpoilersOnly)[0]
                .hint
                .contains("无人返航")
        );
        assert!(demo.search("无人返航", 4).is_empty());
        assert!(spoiler_query("不要剧透：灯塔").is_none());
        assert!(spoiler_query("剧透控制").is_none());
        assert_eq!(spoiler_query("剧透：灯塔"), Some("灯塔"));
        assert_eq!(spoiler_query("剧透一下洛克莫丹"), Some("洛克莫丹"));
        assert_eq!(spoiler_query("剧透"), Some(""));
        assert_eq!(spoiler_query("spoiler: ending"), Some("ending"));
        let mut invalid = example();
        invalid.entries[0].spoiler = true;
        assert!(Pack::compile(invalid).is_err());
    }

    #[test]
    fn scoped_search_never_mixes_editions_and_reports_same_name_ids() {
        let mut doc = example();
        let mut duplicate: Entry = serde_json::from_value(serde_json::json!({
            "id":"quest:lantern-2", "kind":"quest", "name":"点亮灯塔",
            "hint":"第二段只需要核对旧灯塔。", "source":"https://example.org/cloud-harbor/lantern"
        }))
        .unwrap();
        duplicate.aliases.push("Lantern".into());
        doc.entries.push(duplicate);
        let mut catalog = Catalog::default();
        let first = Arc::new(Pack::compile(doc).unwrap());
        catalog.packs.insert("cloud-harbor".into(), first.clone());
        let scope = KnowledgeScope {
            game: "cloud-harbor".into(),
            pack: Some(first),
        };
        let report =
            scope.search_expected("点亮灯塔", 2, Some("demo-1.0"), Some("cloud-harbor-v1"));
        assert_eq!(report.status, SearchStatus::Ambiguous);
        assert_eq!(scope.search("点亮灯塔", 1).status, SearchStatus::Ambiguous);
        assert_eq!(report.matches.len(), 2);
        assert_ne!(report.matches[0].id, report.matches[1].id);
        assert_eq!(report.matches[0].source, report.matches[1].source);
        assert_eq!(
            scope.search("quest:lantern-2", 1).status,
            SearchStatus::Matched
        );
        assert_eq!(
            scope.search("quest:lantern-2", 1).matches[0].id,
            "quest:lantern-2"
        );
        assert_eq!(scope.search("赤脊山", 2).status, SearchStatus::NoMatch);
        let mismatch = scope.search_expected("点亮灯塔", 2, Some("demo-2.0"), None);
        assert_eq!(mismatch.status, SearchStatus::VersionMismatch);
        assert!(mismatch.matches.is_empty());
        assert_eq!(
            scope
                .search_expected("点亮灯塔", 2, None, Some("wrong-revision"))
                .status,
            SearchStatus::RevisionMismatch
        );

        let mut changed = example();
        changed.version = "demo-2.0".into();
        changed.revision = "cloud-harbor-v2".into();
        changed.entries[2].hint = "新版本内容".into();
        catalog.packs.insert(
            "cloud-harbor".into(),
            Arc::new(Pack::compile(changed).unwrap()),
        );
        let after = KnowledgeScope {
            game: "cloud-harbor".into(),
            pack: catalog.packs.get("cloud-harbor").cloned(),
        };
        assert_eq!(
            after.search("点亮灯塔", 2).pack.unwrap().revision,
            "cloud-harbor-v2"
        );
        assert_eq!(after.search("点亮灯塔", 2).matches[0].hint, "新版本内容");
        let pinned = scope.search("点亮灯塔", 2);
        assert_eq!(pinned.pack.unwrap().revision, "cloud-harbor-v1");
        assert_eq!(pinned.matches[0].hint, "守塔人收集三瓶灯油。");
        assert_eq!(pinned.status, SearchStatus::Ambiguous);
        let missing = super::scope("missing-game").search("点亮灯塔", 2);
        assert_eq!(missing.status, SearchStatus::UnknownGame);
        assert!(missing.pack.is_none() && missing.matches.is_empty());
    }

    #[test]
    fn validates_metadata_sources_and_references_before_registering() {
        let mut game = example();
        game.game = "../elsewhere".into();
        assert!(Pack::compile(game).is_err());
        let mut game = example();
        game.name = "名".repeat(65);
        assert!(Pack::compile(game).is_err());
        let mut game = example();
        game.source = "file:///private".into();
        assert!(Pack::compile(game).is_err());
        let mut game = example();
        game.entries[1].source = Some("javascript:alert(1)".into());
        assert!(Pack::compile(game).is_err());
        let mut game = example();
        game.entries[1].id = game.entries[0].id.clone();
        assert!(Pack::compile(game).is_err());
        let mut game = example();
        game.entries[1].map_id = Some("zone:pier".into());
        assert!(Pack::compile(game).is_err());
        let mut game = example();
        game.entries[0].aliases.push("...".into());
        assert!(Pack::compile(game).is_err());
    }
}
