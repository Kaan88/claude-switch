# Tab activity

Start with 00-compare.gif at actual size. The first pair shows the full strip in both themes. The second uses 40 px tabs. The fixtures feed sample activity into the app's tab renderer. 01-reduced-motion.png shows the fixed working shapes. 02-goals.png adds goal rings with and without a waiting badge. 03-goal-widths.png shows the spacing from 36 to 64 px.

The full and narrow folders hold the A strips at 100, 150 and 200 percent. Each has a GIF, a PNG, a reduced-motion still and a goals example. The motion folder has a GIF, a ten-frame sheet and a still at 200 percent for each working mark. The zoom4 versions magnify each device pixel four times. Any B files left from the earlier comparison belong to the prototype.

Every 50 ms the app requests one rectangle spanning the moving marks. A mark-only draw clips painting to each 16 × 16 square and preserves the rest of the bitmap and hit map. Other damage can share the same draw. Switch registers the cursor row and other animation regions with the host again after each mark draw. Hidden and minimized windows, reduced motion and overlays covering the strip do not keep the timer running.

The idle logo follows OpenCode’s [transparent light and dark SVGs](https://github.com/anomalyco/opencode/tree/81e01628186bc405b5731597468f80cabd662ade/services/site/public/brand/files) in the [MIT-licensed repository](https://github.com/anomalyco/opencode/blob/81e01628186bc405b5731597468f80cabd662ade/LICENSE). The notice is included in `OpenCode-LICENSE.txt`. [OpenCode’s guidelines](https://opencode.ai/brand) identify the logo as an Anomaly trademark. It labels the agent only. The 4:5 logo uses whole-pixel strokes, at 16 × 20, 20 × 25 and 24 × 30 device pixels respectively.

## Reproduce

From the worktree root with Cargo, Python, Pillow and Segoe UI available, choose an empty scratch folder and an output folder.

```powershell
$env:TAB_ICON_RAW = Join-Path $env:TEMP 'tab-activity-raw'
cargo test -p claude-switch --locked -- --ignored tab_activity_shots --nocapture
python bins/claude-switch/src/tabs/frames.py $env:TAB_ICON_RAW frames-tab-icons
```

On Windows, run `cargo test -p claude-switch --locked tab_activity_cpu -- --ignored --nocapture` to replay three working tabs above Sessions with a tooltip. The test reports draw-thread CPU for the former three clipped compositions and the single batched draw at 20 Hz. It also compares the previous single composition per tick with paused marks under Settings. It excludes host dispatch, pointer refresh and presentation.
