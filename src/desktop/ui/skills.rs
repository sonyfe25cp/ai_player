//! Browse the exact text that the next authorized pilot will use. File
//! selection, preview, persistence and activation are separate steps.
use super::*;
use crate::desktop::skill_library::Library;
use anyhow::Result;
use azeroth_companion::game::skills::{self as catalog, CustomSkill};
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::Path};

const GUIDE: &str = include_str!("../../../games/wow-forever/CLI.md");
const EXAMPLE: &str = include_str!("../../../games/wow-forever/examples/careful-turn-in/SKILL.md");

#[derive(Default)]
pub(in crate::desktop) struct SkillPage {
    target: String,
    version: Option<String>,
    preview: Option<CustomSkill>,
    confirming_removal: bool,
    guide: bool,
    message: Option<(Color32, String)>,
}

fn title(target: &str) -> &'static str {
    match target {
        "turn-in-quest" => "交任务",
        "take-flight" => "乘坐飞行点",
        "hunt-monster" => "打怪",
        "recover-corpse" => "跑尸复活",
        "navigate" => "前往目的地",
        "general-goal" => "通用目标",
        _ => catalog::CLASSES
            .iter()
            .copied()
            .find(|c| catalog::combat_id(c) == Some(target))
            .unwrap_or("未知职业"),
    }
}

fn pick_file() -> Result<Option<PathBuf>> {
    use windows::{
        Win32::UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::GetActiveWindow},
        core::{PWSTR, w},
    };
    let mut buf = vec![0u16; 32768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        // SAFETY: called on the UI thread. The dialog is modal and releases
        // its borrow of the owner and the UTF-16 buffer before returning.
        hwndOwner: unsafe { GetActiveWindow() },
        lpstrTitle: w!("选择本地 SKILL.md"),
        lpstrFilter: w!("Skill (SKILL.md)\0SKILL.md\0Markdown (*.md)\0*.md\0"),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_NOCHANGEDIR | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_DONTADDTORECENT,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        let code = unsafe { CommDlgExtendedError() }.0;
        anyhow::ensure!(
            code == 0,
            "无法打开文件选择器（{code}），也可将 SKILL.md 拖入页面"
        );
        return Ok(None);
    }
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Ok(Some(OsString::from_wide(&buf[..end]).into()))
}

impl App {
    pub(super) fn skill_controls(&mut self, ui: &mut Ui) {
        self.skill_ui
            .show(ui, &mut self.skill_library, self.control.enabled());
    }
}

impl SkillPage {
    fn choose(&mut self, target: &str, library: &Library) {
        self.target = target.to_owned();
        self.version = library.active(target).map(|s| s.name.clone());
        self.confirming_removal = false;
        self.message = None;
    }

    fn report(&mut self, result: Result<()>, success: &str) -> bool {
        let ok = result.is_ok();
        self.message = Some(match result {
            Ok(()) => (MINT, success.to_owned()),
            Err(err) => (ALERT, format!("{err:#}")),
        });
        ok
    }

    fn review(&mut self, file: Result<CustomSkill>) {
        self.guide = false;
        self.confirming_removal = false;
        self.message = None;
        self.preview = match file {
            Ok(doc) => Some(doc),
            Err(e) => {
                self.report(Err(e), "");
                None
            }
        };
    }

    fn show(&mut self, ui: &mut Ui, library: &mut Library, locked: bool) {
        if self.target.is_empty() {
            self.choose(catalog::SCENES[0], library);
        }
        let editable = !locked && library.load_error().is_none();
        if editable
            && let Some(paths) = ui
                .ctx()
                .input(|i| (!i.raw.dropped_files.is_empty()).then(|| i.raw.dropped_files.clone()))
        {
            self.review(match paths.as_slice() {
                [
                    egui::DroppedFile {
                        path: Some(path), ..
                    },
                ] => CustomSkill::read(path),
                _ => Err(anyhow::anyhow!("请一次拖入一个本地 SKILL.md 文件")),
            });
        }

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(editable, primary("\u{e8e5}", "导入 Skill", 114.))
                .clicked()
            {
                match pick_file() {
                    Ok(Some(path)) => self.review(CustomSkill::read(&path)),
                    Ok(None) => (),
                    Err(err) => self.review(Err(err)),
                }
            }
            if ui.selectable_label(self.guide, "开发指南").clicked() {
                self.guide = !self.guide;
                self.preview = None;
                self.confirming_removal = false;
                self.message = None;
            }
            if ui
                .add_enabled(!locked, Button::new("重新读取"))
                .on_hover_text("从磁盘重新读取本地库。外部源文件的改动需要重新导入。")
                .clicked()
            {
                self.preview = None;
                let reload = library.reload();
                if reload.is_ok() {
                    self.choose(&self.target.clone(), library);
                }
                self.report(reload, "已重新读取本地库");
            }
            ui.colored_label(
                MUTED,
                format!(
                    "本地 {} 份  ·  已启用 {} 份",
                    library.entries().len(),
                    library.active_count()
                ),
            );
        });
        if let Some(error) = library.load_error() {
            ui.colored_label(ALERT,format!("无法读取自定义库，已使用内置策略。修复 game-skills.json 后请重新读取。\n{error}"));
        }
        if locked {
            ui.colored_label(
                ACCENT,
                "本次游戏操作使用授权时选定的版本。请先关闭右上角的「授权操作」，再修改 Skill。",
            );
        }
        if let Some((color, message)) = &self.message {
            ui.colored_label(*color, message);
        }
        if self.preview.is_some() {
            self.preview_panel(ui, library, editable);
            return;
        }

        self.catalog(ui, library);
        if self.guide {
            self.guide_panel(ui, editable);
        } else {
            self.version_panel(ui, library, editable);
        }
    }

    fn catalog(&mut self, ui: &mut Ui, library: &Library) {
        section(ui, "选择场景或职业", |ui| {
            ui.horizontal_wrapped(|ui| {
                for (combat, label) in [(false, "场景策略"), (true, "职业战斗")] {
                    if ui
                        .selectable_label(self.target.starts_with("combat/") == combat, label)
                        .clicked()
                    {
                        self.choose(
                            if combat {
                                catalog::combat_id(catalog::CLASSES[0]).unwrap()
                            } else {
                                catalog::SCENES[0]
                            },
                            library,
                        );
                    }
                }
                if !library.entries().is_empty() {
                    egui::ComboBox::from_id_salt("local-versions")
                        .selected_text("我的 Skill")
                        .width(132.)
                        .show_ui(ui, |ui| {
                            for e in library.entries() {
                                let s = &e.skill;
                                let label = format!(
                                    "{}  ·  {}{}",
                                    title(&s.target),
                                    s.name,
                                    if e.enabled { "  ✓" } else { "" }
                                );
                                if ui
                                    .selectable_label(
                                        self.target == s.target
                                            && self.version.as_ref() == Some(&s.name),
                                        label,
                                    )
                                    .clicked()
                                {
                                    self.choose(&s.target, library);
                                    self.version = Some(s.name.clone());
                                    self.guide = false;
                                }
                            }
                        });
                }
            });
            let combat = self.target.starts_with("combat/");
            ui.horizontal_wrapped(|ui| {
                for id in catalog::targets()
                    .into_iter()
                    .filter(|id| id.starts_with("combat/") == combat)
                {
                    let label = if library.active(id).is_some() {
                        format!("{}  •", title(id))
                    } else {
                        title(id).to_owned()
                    };
                    if ui
                        .selectable_label(id == self.target, label)
                        .on_hover_text(id)
                        .clicked()
                    {
                        self.choose(id, library);
                    }
                }
            });
            ui.colored_label(
                MUTED,
                if combat {
                    "职业策略用于打怪阶段，需要已识别或手动指定职业。圆点表示已启用自定义版本。"
                } else {
                    "圆点表示已启用自定义版本。可将单个 SKILL.md 拖到这里预览。"
                },
            );
        });
    }

    fn preview_panel(&mut self, ui: &mut Ui, library: &mut Library, editable: bool) {
        let Some(doc) = self.preview.clone() else {
            return;
        };
        section(ui, "导入预览", |ui| {
            ui.label(
                RichText::new(format!(
                    "{}  ·  {}  /  {}",
                    title(&doc.target),
                    doc.target,
                    doc.name
                ))
                .color(ACCENT),
            );
            ui.label(&doc.description);
            let old = library.lookup(&doc.target, &doc.name);
            let same = old == Some(&doc);
            let replacing = old.is_some();
            if same {
                ui.colored_label(MINT, "本地已有相同内容，可以直接查看。");
            } else if replacing {
                ui.colored_label(ALERT,"本地已有同名版本。替换会覆盖旧副本，若正在使用该版本，将恢复内置并等待重新启用。");
            } else {
                ui.colored_label(
                    MUTED,
                    "加入本地库会保存此副本。需要单独启用，源文件的改动需重新导入。",
                );
            }
            ui.horizontal_wrapped(|ui| {
                let label = if same {
                    "查看本地版本"
                } else if replacing {
                    "替换本地副本"
                } else {
                    "加入本地库"
                };
                if ui
                    .add_enabled(editable, primary("\u{e73e}", label, 124.))
                    .clicked()
                {
                    let saved = library.import(doc.clone());
                    if saved.is_ok() {
                        self.choose(&doc.target, library);
                        self.version = Some(doc.name.clone());
                        self.preview = None;
                    }
                    self.report(
                        saved,
                        if same {
                            "已打开本地版本"
                        } else {
                            "已保存副本，确认正文后可启用。"
                        },
                    );
                }
                if ui.button("取消").clicked() {
                    self.preview = None;
                    self.message = None;
                }
            });
            ui.separator();
            ui.add(egui::Label::new(&doc.body).wrap().selectable(true));
        });
    }

    fn version_panel(&mut self, ui: &mut Ui, library: &mut Library, editable: bool) {
        let target = self.target.clone();
        let active = library.active(&target).map(|s| s.name.clone());
        let heading = format!("{}    ·    {}", title(&target), target);
        section(ui, &heading, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    MINT,
                    format!("正在使用   {}", active.as_deref().unwrap_or("内置版本")),
                );
                if active.is_some()
                    && ui.add_enabled(editable, Button::new("恢复内置")).clicked()
                    && self.report(
                        library.select(&target, None),
                        "已恢复内置，保留所有自定义副本。",
                    )
                {
                    self.version = None;
                    self.confirming_removal = false;
                }
            });
            let active = library.active(&target).map(|s| s.name.clone());
            if library.entries().iter().any(|e| e.skill.target == target) {
                ui.horizontal_wrapped(|ui| {
                    ui.label("预览");
                    if ui
                        .selectable_value(&mut self.version, None, "内置版本")
                        .changed()
                    {
                        self.confirming_removal = false;
                        self.message = None;
                    }
                    for entry in library
                        .entries()
                        .iter()
                        .filter(|e| e.skill.target == target)
                    {
                        let name = &entry.skill.name;
                        if ui
                            .selectable_value(&mut self.version, Some(name.clone()), name)
                            .changed()
                        {
                            self.confirming_removal = false;
                            self.message = None;
                        }
                    }
                });
            }

            if let Some(doc) = self
                .version
                .as_ref()
                .and_then(|name| library.lookup(&target, name))
                .cloned()
            {
                ui.colored_label(
                    MUTED,
                    "只启用可信策略。匹配时正文会发给模型，操作权限和结果校验保持不变。",
                );
                ui.horizontal_wrapped(|ui| {
                    if self.version != active
                        && ui
                            .add_enabled(editable, primary("\u{e73e}", "启用", 84.))
                            .clicked()
                    {
                        self.confirming_removal = false;
                        self.report(
                            library.select(&target, Some(&doc.name)),
                            "已启用，下次授权时加载。",
                        );
                    }
                    if ui.button("复制源码").clicked() {
                        ui.ctx().copy_text(doc.source());
                    }
                    if ui.add_enabled(editable, Button::new("移除")).clicked() {
                        self.confirming_removal = true;
                    }
                });
                if self.confirming_removal {
                    ui.colored_label(
                        ALERT,
                        format!(
                            "移除本地副本 {}？源文件会保留，正在使用的版本将回退到内置。",
                            doc.name
                        ),
                    );
                    ui.horizontal(|ui| {
                        if ui.add_enabled(editable, Button::new("确认移除")).clicked() {
                            let result = library.remove(&target, &doc.name);
                            if result.is_ok() {
                                self.choose(&target, library);
                            }
                            self.report(result, "已移除本地副本。");
                        }
                        if ui.button("取消").clicked() {
                            self.confirming_removal = false;
                        }
                    });
                }
                ui.separator();
                ui.label(&doc.description);
                ui.add(egui::Label::new(&doc.body).wrap().selectable(true));
            } else {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("复制开发模板").clicked()
                        && let Ok(source) = catalog::template(&target, &draft_name(&target))
                    {
                        ui.ctx().copy_text(source);
                        self.message = Some((
                            MINT,
                            "已复制含 target 的模板，请粘贴到 UTF-8 编码的 SKILL.md。".into(),
                        ));
                    }
                    ui.colored_label(MUTED, "修改后可用 CLI 校验，再导入本地库。");
                });
                ui.separator();
                if let Some((_, body)) =
                    catalog::builtin_source(&target).and_then(|s| s.split_once("\n---"))
                {
                    ui.add(egui::Label::new(body.trim()).wrap().selectable(true));
                }
            }
        });
    }

    fn guide_panel(&mut self, ui: &mut Ui, editable: bool) {
        section(
            ui,
            &format!("为「{}」开发 Skill", title(&self.target)),
            |ui| {
                ui.label("1. 在 PowerShell 运行下方命令。init 会从该目标的内置策略创建草稿，已有文件不会被覆盖。");
                if !cli_path().is_file() {
                    ui.colored_label(ALERT,"未找到 wow.exe。源码用户请在项目根目录构建 wow，发行版用户请检查同版本的 pi 目录。");
                }
                let commands = starter(&self.target);
                ui.add(
                    egui::Label::new(RichText::new(&commands).monospace().size(13.).color(MINT))
                        .wrap()
                        .selectable(true),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui.button("复制命令").clicked() {
                        ui.ctx().copy_text(commands);
                    }
                    if ui
                        .add_enabled(editable, Button::new("预览交任务示例"))
                        .clicked()
                    {
                        self.review(CustomSkill::parse(EXAMPLE));
                    }
                    if ui.button("复制完整指南").clicked() {
                        ui.ctx().copy_text(GUIDE.into());
                    }
                });
                ui.label("2. 编辑草稿并保存为 UTF-8。重新运行 check 和 plan，核对 applied_skills 与 guidance。");
                ui.label("3. 导入 SKILL.md，确认正文后加入本地库并启用。Skill 只提供文字策略，不能执行脚本或增加权限。");
                ui.collapsing("展开完整 CLI 指南", |ui| {
                    ui.add(egui::Label::new(GUIDE).wrap().selectable(true));
                });
            },
        );
    }
}

fn draft_name(target: &str) -> String {
    format!("my-{}", target.replace('/', "-"))
}

fn cli_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().unwrap_or(Path::new("."));
    match crate::packaged_version() {
        Some(v) => dir.join(format!("pi-{v}")).join("wow.exe"),
        None => dir.join("wow.exe"),
    }
}

fn starter(target: &str) -> String {
    let cli = cli_path().to_string_lossy().replace('\'', "''");
    let name = draft_name(target);
    let goal = match target {
        "turn-in-quest" => "交任务《悬赏：黑石氏族》",
        "take-flight" => "坐飞机去湖畔镇",
        "recover-corpse" => "跑尸",
        "navigate" => "走到湖畔镇",
        "general-goal" => "打开地图",
        _ => "杀两只黑石勇士",
    };
    let class = if target.starts_with("combat/") {
        format!(" '{}'", title(target))
    } else {
        String::new()
    };
    format!(
        "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n$wow = '{cli}'\n$work = Join-Path $HOME 'Xideng-Skill-Lab'\n& $wow skill init {target} {name} $work\n$file = Join-Path $work '{name}\\SKILL.md'\n& $wow skill check $file\n& $wow plan '{goal}'{class} --skill $file"
    )
}

#[cfg(test)]
mod tests;
