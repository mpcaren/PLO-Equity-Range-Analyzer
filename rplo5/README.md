# rplo5 — the engine from R

> **Frozen.** This package still works, but new features go into the
> [native app](../native/README.md) only. Here, only bugs get fixed.

Full wrapper of the C engine. Needs Rtools (R's C toolchain) once:
install from https://cran.r-project.org/bin/windows/Rtools/ then

```r
install.packages("C:/PLO software/rplo5", repos = NULL, type = "source")
library(rplo5)

plo5_load_ranks("C:/PLO software/plo5rank.bin")
plo5_equity(c("AhAdKcKd7c", "70-100"), board = "Kh7d2s")
plo5_equity(c("AhAdKhKd7s", "random"))          # equity vs random
plo5_rank_board("Kh7d2s")                        # build flop ranking
plo5_hand_percentile("AhAd2c2d9c", "Kh7d2s")     # -> 94.8
plo5_percentile_hand(30)                         # 30th pct preflop hand
```

`plo5_equity` returns a data.frame (hand, equity, win, tie, ci95) — ready
for ggplot2. The package carries copies of the C engine's sources: after a
change there, run `make sync-r` in the repository root and reinstall
(`make check-r` tells you if they differ, and so does CI).
