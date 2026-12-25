# Session and terminal design choices

These are offscreen drawings with sample data. A and B are independent choices for each dialog. The normal window is 680 pixels wide and the narrow one is 368. Select an image to inspect it at its original size.

## New session

**A · Choose the kind first.** The model or account field follows the selected kind. Without a native endpoint, the main button opens endpoint setup and keeps the chosen folder. The order works well on small screens, but changing projects means moving past the kind selector each time.

**B · Choose the folder first.** Recent folders and search stay together. The second column shows only settings that apply to the selected kind. The Claude example has an account and worktree option. Native would replace the account with a model or the setup action shown in A. Desktop chooses its own folder and hides the CLI-only JSON option. Codex opens a CLI in the chosen folder without a Claude account. The Claude worktree checkbox is a proposed addition. This makes switching projects quick, but the mode and account move below the folder list on a narrow screen.

**Light**

| A | B |
|---|---|
| ![New session A, light, normal](new-a-light-normal.png) | ![New session B, light, normal](new-b-light-normal.png) |
| ![New session A, light, narrow](new-a-light-narrow.png) | ![New session B, light, narrow](new-b-light-narrow.png) |

**Dark**

| A | B |
|---|---|
| ![New session A, dark, normal](new-a-dark-normal.png) | ![New session B, dark, normal](new-b-dark-normal.png) |
| ![New session A, dark, narrow](new-a-dark-narrow.png) | ![New session B, dark, narrow](new-b-dark-narrow.png) |

## Review handover

**A · Edit before continuing.** Start with the name, read the preview, then choose the destination with the same picker as New session. The single column gives long summaries more room, but pushes Continue down the page.

**B · Compare the preview and destination.** The summary stays visible alongside the name and account at normal width. The shorter lines make dense summaries harder to read. Both versions keep the current tab and wait for the new session to exist before deleting the original.

**Light**

| A | B |
|---|---|
| ![Review handover A, light, normal](review-a-light-normal.png) | ![Review handover B, light, normal](review-b-light-normal.png) |
| ![Review handover A, light, narrow](review-a-light-narrow.png) | ![Review handover B, light, narrow](review-b-light-narrow.png) |

**Dark**

| A | B |
|---|---|
| ![Review handover A, dark, normal](review-a-dark-normal.png) | ![Review handover B, dark, normal](review-b-dark-normal.png) |
| ![Review handover A, dark, narrow](review-a-dark-narrow.png) | ![Review handover B, dark, narrow](review-b-dark-narrow.png) |

## Plain terminal

**A · Set the default as you go.** A single list shows every installed shell and each WSL distribution. The shell name stays in the tab title. Making a new default takes one click, which also makes an accidental change easier.

**B · Keep the default separate.** The default profile is marked in the list. A separate action changes it, so opening another shell is safe for one-off work. The two columns keep recent folders close, but on narrow screens the folder picker sits below all profiles. Neither option starts an agent session.

### Windows and WSL

**Light**

| A | B |
|---|---|
| ![Plain terminal A, light, normal](terminal-a-light-normal.png) | ![Plain terminal B, light, normal](terminal-b-light-normal.png) |
| ![Plain terminal A, light, narrow](terminal-a-light-narrow.png) | ![Plain terminal B, light, narrow](terminal-b-light-narrow.png) |

**Dark**

| A | B |
|---|---|
| ![Plain terminal A, dark, normal](terminal-a-dark-normal.png) | ![Plain terminal B, dark, normal](terminal-b-dark-normal.png) |
| ![Plain terminal A, dark, narrow](terminal-a-dark-narrow.png) | ![Plain terminal B, dark, narrow](terminal-b-dark-narrow.png) |

### Installed Unix shells

**Light**

| A | B |
|---|---|
| ![Plain terminal A, light, normal](unix-a-light-normal.png) | ![Plain terminal B, light, normal](unix-b-light-normal.png) |
| ![Plain terminal A, light, narrow](unix-a-light-narrow.png) | ![Plain terminal B, light, narrow](unix-b-light-narrow.png) |

**Dark**

| A | B |
|---|---|
| ![Plain terminal A, dark, normal](unix-a-dark-normal.png) | ![Plain terminal B, dark, normal](unix-b-dark-normal.png) |
| ![Plain terminal A, dark, narrow](unix-a-dark-narrow.png) | ![Plain terminal B, dark, narrow](unix-b-dark-narrow.png) |

## Recreating the drawings

From the repository root, copy [render.rs](render.rs) to a temporary `bins/claude-switch/examples/render.rs` and run `cargo run --locked -p claude-switch --example render`. The example uses the app’s pinned painter and palettes. Remove the temporary example afterward.
