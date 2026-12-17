# Tab activity preview

Open `00-compare.gif` at actual size for the two designs in both themes. The upper rows show the full strip. The lower pair uses 40 px tabs. `00-compare.png` freezes the comparison and `01-reduced-motion.png` shows the fixed phase.

- A uses the account colour for both the pulsing and the stationary asterisk. The painter adjusts contrast against the tab background.
- B keeps the 9 px account dot and places a pulsing orange asterisk beside it while working.
- The fixed Sessions tab precedes the six sample tabs. The active tab is Claude · Switch. Switch and Review share the blue account. Toolkit uses violet. The 8 px waiting badge retains its background cutout and sits 2 px farther up and right on the larger marks.

The `full` and `narrow` folders contain PNG, GIF and `-still.png` versions of each strip, for A and B, dark and light, at 100, 150 and 200 percent. For example, `full/strip-B-dark-150.gif` and `narrow/narrow-A-light-100.png`.

In `motion`, look for `sphere`, `claude-A` or `claude-B`, then theme and `200`. Each has a GIF, a ten-frame contact sheet (`-10.png`) and a reduced-motion image (`-still.png`). The `-zoom4` versions enlarge the same device pixels four times with nearest-neighbour sampling.

## What to judge

B makes the account and working state easiest to distinguish, especially with motion off. A takes less space, though a moving asterisk can briefly look idle. The sphere is an original drawing with a stationary grid and two moving highlights. At 100% only about five dots fit across the 16 px diameter. The motion reads better than the depth. The larger scales show the curve more clearly.

The idle logo follows OpenCode’s [transparent light and dark SVGs](https://github.com/anomalyco/opencode/tree/81e01628186bc405b5731597468f80cabd662ade/services/site/public/brand/files) in the [MIT-licensed repository](https://github.com/anomalyco/opencode/blob/81e01628186bc405b5731597468f80cabd662ade/LICENSE). The notice is included in `OpenCode-LICENSE.txt`. [OpenCode’s guidelines](https://opencode.ai/brand) identify the logo as an Anomaly trademark. It labels the agent only. The 4:5 logo uses whole-pixel strokes, at 16 × 20, 20 × 25 and 24 × 30 device pixels respectively.

## Offscreen measurements

The renderer uses the real tab strip, fixed sample states and a retained bitmap. It clips independently around each working mark, including the one under the waiting badge. A dedicated Animator requested 30 ticks in 1.5 seconds for both one and three working tabs. Neither idle nor reduced motion requested a next frame. A pixel comparison checked all exported sequences against the three clips.

| Scale | One sphere, px/tick | Three marks, px/tick | One sphere, ms/tick | Three marks, ms/tick |
| --- | ---: | ---: | ---: | ---: |
| 100% | 256 | 768 | 0.04–0.06 | 0.33–0.51 |
| 150% | 576 | 1,728 | 0.09–0.12 | 0.45–0.65 |
| 200% | 1,024 | 3,072 | 0.15–0.24 | 0.64–0.83 |

Times are the range of 30-tick averages across the four full strips in one Windows debug run. Three marks means two spheres and one asterisk. Timings exclude initial layout, encoding and window presentation. The clock advances by scheduled deadlines. A live integration would need to check host damage coalescing and derive activity from live agent data. OpenCode chat exposes Running and Stopping. Claude’s TurnActivity records a prompt and waiting state without an explicit running flag.

## Reproduce

From the worktree root with Cargo, Python, Pillow and Segoe UI available, choose an empty scratch folder and an output folder.

```powershell
$env:TAB_ICON_RAW = Join-Path $env:TEMP 'tab-activity-raw'
cargo test -p claude-switch --locked -- --ignored tab_activity_shots --nocapture
python bins/claude-switch/src/tabs/frames.py $env:TAB_ICON_RAW frames-tab-icons
```
