// Run as a temporary example of the claude-switch package from the workspace root.
use mdshared_text::Bitmap;
use mdshared_ui::{
    gfx::{Face, Gfx, Painter, Rect},
    theme::{DARK, LIGHT, Palette},
};

struct Sheet<'a, 'b> {
    p: &'a mut Painter<'b>,
    theme: Palette,
    x: f32,
    y: f32,
    w: f32,
}
impl Sheet<'_, '_> {
    fn label(&mut self, s: &str, title: bool) {
        let size = if title { 21. } else { 13. };
        let face = if title { Face::Semibold } else { Face::Ui };
        assert!(self.p.measure(face, size, s) <= self.w, "{s}");
        self.p.text(
            face,
            size,
            self.x,
            self.y + 13.,
            s,
            if title { self.theme.text } else { self.theme.muted },
            self.w,
        );
        self.y += if title { 41. } else { 29. };
    }
    fn row(&mut self, labels: &[&str], selected: usize, primary: bool) {
        let n = labels.len() as f32;
        let w = (self.w + 6.) / n - 6.;
        for (i, s) in labels.iter().enumerate() {
            let r = Rect::new(self.x + i as f32 * (w + 6.), self.y, w, 36.);
            let t = &self.theme;
            let (bg, fg, line) = if i != selected {
                (t.field, t.text, t.line)
            } else if primary {
                (t.accent, t.on_accent, t.accent)
            } else {
                (t.on, t.accent, t.accent)
            };
            self.p.frame(r, 6., bg, line);
            assert!(self.p.measure(Face::Semibold, 13., s) < w - 8., "{s} {w}");
            self.p.text_center(Face::Semibold, 13., r, s, fg);
        }
        self.y += 44.;
    }
    fn field(&mut self, label: &str, value: &str) {
        self.label(label, false);
        self.row(&[value], 99, false);
    }
    fn picker(&mut self, selected: usize) {
        self.row(&["Claude", "Native", "Codex"], selected, false);
    }
    fn folder(&mut self) {
        self.field("Folder", "Search recent folders…");
        self.row(&["~/atlas", "~/docs", "Browse…"], 0, false);
    }
    fn preview(&mut self) {
        self.label("Handover preview", false);
        let t = &self.theme;
        self.p.frame(Rect::new(self.x, self.y, self.w, 110.), 8., t.pane, t.line);
        self.x += 14.;
        self.w -= 28.;
        self.y += 10.;
        for line in [
            "Fixed the timezone in the export.",
            "Next, test the midnight boundary.",
            "See src/export.rs and tests/dates.rs.",
        ] {
            self.label(line, false);
        }
        self.x -= 14.;
        self.w += 28.;
        self.y += 23.;
    }
    fn draw(&mut self, kind: &str, b: bool) {
        let unix = kind == "unix";
        let wide = self.w > 500.;
        let split = b && wide;
        let width = self.w;
        let start = self.y;
        let title = match kind {
            "new" => "New session",
            "review" => "Review handover",
            _ => "New terminal",
        };
        self.label(title, true);
        let top = self.y;
        if split {
            self.w = (width - 32.) / 2.;
        }
        match kind {
            "new" if b => self.folder(),
            "new" => {
                self.label("Session kind", false);
                self.picker(1);
                self.folder();
            }
            "review" if b => self.preview(),
            "review" => {
                self.field("Name", "Midnight export fix");
                self.preview();
            }
            _ => {
                self.label(if b { "Choose a profile" } else { "Shell" }, false);
                let names: &[&str] = if unix {
                    &["zsh", "bash", "fish"]
                } else {
                    &[
                        "PowerShell 7",
                        "Windows PowerShell",
                        "Command Prompt",
                        "Git Bash",
                        "WSL · Ubuntu",
                        "WSL · Debian",
                    ]
                };
                for (i, s) in names.iter().enumerate() {
                    if b && i == 0 {
                        self.row(&[if unix { "zsh   ·   Default" } else { "PowerShell 7   ·   Default" }], 0, false);
                    } else {
                        self.row(&[s], if i == 0 && !b { 0 } else { 99 }, false);
                    }
                }
            }
        }
        let left = self.y;
        if split {
            self.y = top;
            self.x += self.w + 32.;
        } else {
            self.y += 8.;
        }
        let action = match kind {
            "new" if b => {
                self.label("Session kind", false);
                self.picker(0);
                self.field("Claude account", "Studio   ▾");
                self.row(&["CLI", "Desktop"], 0, false);
                self.row(&["☐  Open in JSON mode"], 99, false);
                self.row(&["☑  Use a new worktree"], 0, false);
                "Start session"
            }
            "new" => {
                self.field("Native model", "No endpoint configured");
                self.label("Add an endpoint to choose a model.", false);
                self.field("Mode", "Ask   ▾");
                self.row(&["☐  Use a new worktree"], 99, false);
                "Add endpoint…"
            }
            "review" => {
                if b {
                    self.field("Name", "Midnight export fix");
                }
                self.label("Continue in", false);
                self.picker(if b { 0 } else { 1 });
                if b {
                    self.field("Claude account", "Studio   ▾");
                } else {
                    self.field("Native model", "Atlas Large   ▾");
                }
                self.label("The new session opens in this tab.", false);
                self.row(&["☑  Delete original after creation"], 0, false);
                "Continue"
            }
            _ => {
                if b {
                    self.folder();
                } else {
                    self.field("Starting folder", "~/atlas     ·     Browse…");
                }
                self.field("Tab name", if unix { "zsh   ·   atlas" } else { "PowerShell 7   ·   atlas" });
                self.row(
                    &[if b { "Change default…" } else { "☑  Make this my default shell" }],
                    if b { 99 } else { 0 },
                    false,
                );
                "Open terminal"
            }
        };
        if split {
            self.x -= self.w + 32.;
            self.w = width;
            self.y = self.y.max(left);
        }
        self.y += 20.;
        self.p.fill(Rect::new(self.x, self.y, self.w, 1.), self.theme.line);
        self.y += 17.;
        self.x += self.w - 300.;
        self.w = 300.;
        self.row(&["Cancel", action], 1, true);
        self.y += start - 8.;
    }
}
fn main() {
    let mut gfx = Gfx::new();
    for kind in ["new", "review", "terminal", "unix"] {
        for (proposal, b) in [("a", false), ("b", true)] {
            for (mode, theme) in [("light", LIGHT), ("dark", DARK)] {
                for (size, w) in [("normal", 680.), ("narrow", 368.)] {
                    let mut h = 900.;
                    for pass in 0..2 {
                        let mut bmp = Bitmap::new(w as u32, h as u32);
                        let mut p = Painter::new(&mut bmp, &mut gfx, 1.);
                        p.fill(Rect::new(0., 0., w, h), theme.popup);
                        let mut sheet = Sheet { p: &mut p, theme, x: 24., y: 22., w: w - 48. };
                        sheet.draw(kind, b);
                        h = sheet.y;
                        if pass == 1 {
                            bmp.write_png(
                                &std::path::Path::new("docs/mockups")
                                    .join(format!("{kind}-{proposal}-{mode}-{size}.png")),
                            )
                            .unwrap();
                        }
                    }
                }
            }
        }
    }
}
