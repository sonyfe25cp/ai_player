use super::*;
use egui::{Event, FullOutput, Pos2, RawInput, Rect, Vec2};

struct Screen {
    ctx: egui::Context,
    screen: Rect,
    path: PathBuf,
    library: Library,
    page: SkillPage,
    locked: bool,
}

impl Screen {
    fn new(size: Vec2) -> Self {
        let ctx = egui::Context::default();
        theme(&ctx);
        let path = std::env::temp_dir().join(format!(
            "skill-screen-{}-{}.json",
            std::process::id(),
            size.x
        ));
        assert!(!path.exists());
        Self {
            ctx,
            path: path.clone(),
            screen: Rect::from_min_size(Pos2::ZERO, size),
            library: Library::load(Some(path)),
            page: SkillPage::default(),
            locked: false,
        }
    }
    fn draw(&mut self, events: Vec<Event>, file: Option<PathBuf>) -> FullOutput {
        self.ctx.run(
            RawInput {
                screen_rect: Some(self.screen),
                events,
                dropped_files: file
                    .into_iter()
                    .map(|path| egui::DroppedFile {
                        path: Some(path),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = 14.;
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.page.show(ui, &mut self.library, self.locked);
                    });
                });
            },
        )
    }

    fn click(&mut self, label: &str) {
        self.draw(vec![], None);
        let output = self.draw(vec![], None);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| {
                let egui::Shape::Text(t) = &shape.shape else {
                    return None;
                };
                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                (t.galley.text() == label
                    && self.screen.contains_rect(bounds)
                    && shape.clip_rect.contains_rect(bounds))
                .then_some(bounds.center())
            })
            .unwrap_or_else(|| panic!("{label} was missing or clipped on {:?}", self.screen));
        for pressed in [true, false] {
            self.draw(
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                None,
            );
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.library.entries().is_empty() && !self.path.exists() {
            return;
        }
        std::fs::remove_file(&self.path).unwrap();
    }
}

#[test]
fn drag_preview_import_activate_restore_and_remove_a_local_copy() {
    // The settings tab leaves roughly this much content at minimum window size.
    for size in [vec2(550., 490.), vec2(780., 650.)] {
        let mut screen = Screen::new(size);
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("games/wow-forever/examples/careful-turn-in/SKILL.md");
        screen.draw(vec![], None);
        screen.locked = true;
        screen.draw(vec![], Some(file.clone()));
        assert!(screen.page.preview.is_none());
        screen.locked = false;
        screen.draw(vec![], Some(file.clone()));
        assert_eq!(
            screen.page.preview.as_ref().unwrap().name,
            "careful-turn-in"
        );
        assert!(!screen.path.exists());
        screen.click("加入本地库");
        assert_eq!(screen.library.entries().len(), 1);
        assert_eq!(screen.library.active_count(), 0);
        screen.click("启用");
        let active = Library::load(Some(screen.path.clone()));
        assert_eq!(
            active.active("turn-in-quest").unwrap().name,
            "careful-turn-in"
        );
        screen.locked = true;
        screen.click("恢复内置");
        assert_eq!(screen.library.active_count(), 1);
        screen.locked = false;
        screen.click("恢复内置");
        assert_eq!(screen.library.active_count(), 0);
        screen.click("careful-turn-in");
        screen.click("移除");
        assert_eq!(screen.library.entries().len(), 1);
        screen.click("确认移除");
        assert!(screen.library.entries().is_empty());
        assert!(file.is_file());
    }
}

#[test]
fn developer_guide_generates_templates_and_opens_the_shipped_example() {
    let mut screen = Screen::new(vec2(790., 780.));
    screen.click("职业战斗");
    screen.click("法师");
    screen.click("开发指南");
    assert_eq!(screen.page.target, "combat/mage");
    assert!(screen.page.guide);
    assert!(starter(&screen.page.target).contains("'法师' --skill $file"));
    screen.click("预览交任务示例");
    assert_eq!(
        screen.page.preview.as_ref().unwrap().target,
        "turn-in-quest"
    );
    screen.click("取消");
    assert!(screen.page.preview.is_none() && !screen.path.exists());
    for id in catalog::targets() {
        let draft = catalog::template(id, &draft_name(id)).unwrap();
        assert_eq!(CustomSkill::parse(&draft).unwrap().target, id);
        assert!(starter(id).contains(&format!("skill init {id} ")));
        assert_ne!(title(id), "未知职业");
    }
}
