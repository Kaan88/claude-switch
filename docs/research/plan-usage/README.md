# Plan usage research (2026-12-14)

> **Status (2026-12-22):** "Nothing here is built yet" below is as of 2026-12-14. The one feature taken
> from it, the handover offer after a long idle, is built (#63).

> Where this ended and what is left to do: [`../README.md`](../README.md) (2026-12-14).

How plan usage is counted and which Switch features would get the most work out of a Claude plan. The goal is fewer plan tokens per unit of useful work, not the best possible context.

- [`study-2026-12-14.md`](study-2026-12-14.md): the main study. It holds measurements on the owner's own transcripts, merged with the second study, the owner's decisions and one ranked list of features with an implementation plan. The scripts it used are in [`scripts/`](scripts/): `usage_scan.py` scans transcripts, then `weights.py` and `handover2.py` analyse the results. They read local transcripts only and need pandas.
- [`astra/`](astra/): a second, independent study (GPT-6.2 Astra), kept as delivered. It covers published measurements, a reanalysis of a public Code Mode benchmark and a read of Switch's source. It includes an offline audit script (`switch_usage.py`, standard library only) and the benchmark results it computed (`Code-Mode-Results.csv`).

- [`zai/`](zai/): a third study (z.ai), kept as delivered (PDF), from published sources and a read of the repository, with no measurements of its own. [`zai/review.md`](zai/review.md) compares it with the main study: it changes nothing in the ranking; its top item (tool-output trimming, 25–35%) is contradicted by the owner's data, and it adds one small idea (a transcript-range command).

Nothing here is built yet. The owner decides which features to build.
