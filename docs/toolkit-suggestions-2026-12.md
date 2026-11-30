# Toolkit suggestions, 2026-12

New pieces merged in markdown-shared-rs (main 79e7fb9): `propgrid` (#135), `controls::number::NumberField` (#136), `datepicker` (#137), the `taskbar` count badge and `mdshared_ui::Image` (#134). `combo` (#139) is not merged yet and is left out. Read `docs/features/*.md` and the CATALOGUE row in the toolkit before adopting. Each item below needs a toolkit pin at or after 79e7fb9.

| Where | Piece | What it replaces or fills | Effort |
|---|---|---|---|
| `bins/claude-switch/src/details.rs:55-81` | `propgrid` | The session facts (Branch, Last active, Size, Last ran in, Topic, About) are drawn by hand at a fixed `LABEL_W`; a grid gives a measured label column, wrapping for long About text and copyable values. "Last ran as" with its colour dot stays custom or goes below the grid. | M |
