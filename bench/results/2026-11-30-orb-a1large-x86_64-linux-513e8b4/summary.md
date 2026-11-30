# Wall-time benchmarks on a cloud orb

[S] Amp `a1.large` cloud orb (not the Ryzen desktop used for the previous
results). [M] Guest: x86_64 KVM, Intel Xeon @ 2.60 GHz, 8 vCPUs across 4
reported cores, 15 GiB visible RAM, Debian 13.7, Linux 6.1.189+, glibc 2.41.
The runner pinned children to CPU 2 with `taskset`; CPU 3 is its SMT sibling.
No other benchmark or build ran alongside either pass; cloud host load was
not controlled.

[M] Run A: 2026-11-30 17:30:32–17:34:25 UTC; run B: 17:34:25–17:38:05 UTC.
Each was a separate invocation of
`cargo xtask bench --engines cpython,qjs,monty,micro-monty,micro-monty-main --reps 20 --out-dir <dir>`.
The harness used one untimed warm-up and 20 timed fresh processes per
successful cell, rotating engine order and checking every checksum.
Wall time is spawn to exit, including pinning and startup, without a timeout wrapper.
Run A is the primary run; the engine reports, `samples.jsonl` and `manifest.json`
are its unmodified harness output. Run B is used below to show repeatability.

Engines:

- [M] CPython 3.14.7 (the orb's uv build), QuickJS 2026-06-04 and Monty CLI 1.4.0.
  [S] QuickJS was built with `make qjs` from dquickts `b51e92c0c7ca3b0ae7afff1a1f2de8baf2e7a34a`,
  matching the earlier build recipe; Monty came from the `pydantic-monty-runtime` 1.4.0 wheel.
  [M] The Monty binary hash also matches the prior Ryzen run's manifest.
- [S] micro-monty main `513e8b4a638069dcb12cc7cd175017a075b036b2` and release
  `v0.0.3` (`b3dacbd8d723e762fc4aee3714ebe84c65ece419`) were built separately
  with their own `cargo xtask shipped-mm` recipes. `MM` is current main;
  `MM_MAIN` (reported as `micro-monty-main`) is the tag, not current main.
  Both workspaces declare version 0.0.3. [M] Both builds used rustc 1.100.0;
  `manifest.json` identifies the distinct binaries by hash.

## Run A: median / minimum wall time in ms [M]

| Program | CPython | QuickJS | Monty | micro-monty main | v0.0.3 control |
|---|---:|---:|---:|---:|---:|
| startup | 13.3 / 12.4 | 2.9 / 2.7 | 3.6 / 3.4 | 2.5 / 2.3 | 2.5 / 2.3 |
| fib | 35.1 / 34.2 | 21.9 / 21.4 | 107.6 / 105.2 | 25.4 / 24.8 | 25.4 / 24.8 |
| loop | 223.1 / 196.1 | 70.2 / 67.5 | 246.3 / 240.7 | 77.2 / 75.9 | 77.5 / 76.2 |
| dict | 148.8 / 138.7 | 139.8 / 129.3 | 200.9 / 188.4 | 135.6 / 126.7 | 134.3 / 126.7 |
| str | 48.1 / 46.7 | 39.6 / 38.4 | 72.8 / 71.6 | 52.0 / 50.4 | 52.2 / 50.7 |
| json | 200.9 / 189.5 | 227.0 / 218.4 | 239.3 / 232.4 | 113.7 / 111.1 | 111.0 / 107.9 |
| closure | 90.4 / 84.2 | 39.1 / 37.7 | 192.5 / 189.8 | 49.7 / 48.4 | 49.3 / 48.4 |
| classes | 102.1 / 95.4 | 87.5 / 84.9 | 485.5 / 455.8 | 108.1 / 103.8 | 107.9 / 102.7 |
| generators | 91.6 / 88.5 | 110.7 / 107.1 | failed | 145.5 / 140.6 | 190.5 / 185.0 |
| exceptions | 81.9 / 79.5 | 65.0 / 62.9 | failed | 102.8 / 99.1 | 109.4 / 104.0 |
| fmt | 107.3 / 104.0 | 91.5 / 89.0 | 197.2 / 190.5 | 197.8 / 187.2 | 217.8 / 199.6 |
| sort | 157.8 / 144.7 | 304.1 / 282.2 | 439.3 / 406.7 | 198.5 / 162.2 | 206.8 / 176.8 |
| interp | 101.2 / 95.9 | 182.8 / 175.3 | 490.5 / 471.6 | 188.5 / 182.8 | 209.4 / 196.5 |
| held | 142.0 / 135.4 | 201.9 / 194.3 | failed | 273.8 / 256.2 | 269.2 / 252.9 |
| aio | 171.7 / 166.5 | 135.1 / 130.6 | failed | 68.6 / 64.2 | 67.8 / 66.3 |
| bytearray | 92.1 / 81.8 | 115.3 / 105.9 | failed | 107.3 / 103.1 | 142.5 / 130.0 |
| floats | 124.4 / 115.3 | 57.5 / 55.7 | 188.3 / 183.2 | 158.3 / 149.3 | 156.7 / 145.4 |

[M] Both runs had 80 successful cells and the same 5 Monty failures. The
harness exited 1 on each run and retained the other cells. Failed cells
have no performance score. The Monty tracebacks report:

- `generators` and `held`: `NotImplementedError` for `yield` expressions.
- `exceptions`: `NotImplementedError` for class inheritance and metaclasses.
- `aio`: `AttributeError` for `asyncio.create_task`.
- `bytearray`: `NameError` for `bytearray`.

## Ratios and run-to-run spread

Each ratio [M] is the run A micro-monty median divided by the corresponding
engine median (lower is faster). `Δ` [E] is the absolute difference between
the ratios computed separately from run A and run B medians. It estimates
repeatability, not a confidence interval; timing shifts shared by both engines
can cancel in the ratio. Calculations use unrounded samples.

| Program | CPython | QuickJS | Monty | v0.0.3 |
|---|---:|---:|---:|---:|
| startup | 0.186× (Δ 0.004) | 0.860× (Δ 0.012) | 0.692× (Δ 0.011) | 0.994× (Δ 0.006) |
| fib | 0.726× (Δ 0.027) | 1.162× (Δ 0.038) | 0.236× (Δ 0.004) | 1.001× (Δ 0.023) |
| loop | 0.346× (Δ 0.002) | 1.100× (Δ 0.000) | 0.314× (Δ 0.006) | 0.996× (Δ 0.019) |
| dict | 0.911× (Δ 0.037) | 0.970× (Δ 0.029) | 0.675× (Δ 0.007) | 1.010× (Δ 0.010) |
| str | 1.082× (Δ 0.025) | 1.312× (Δ 0.007) | 0.715× (Δ 0.003) | 0.996× (Δ 0.003) |
| json | 0.566× (Δ 0.004) | 0.501× (Δ 0.011) | 0.475× (Δ 0.003) | 1.024× (Δ 0.007) |
| closure | 0.550× (Δ 0.002) | 1.273× (Δ 0.007) | 0.258× (Δ 0.001) | 1.008× (Δ 0.003) |
| classes | 1.059× (Δ 0.020) | 1.235× (Δ 0.004) | 0.223× (Δ 0.002) | 1.003× (Δ 0.019) |
| generators | 1.589× (Δ 0.013) | 1.314× (Δ 0.019) | failed | 0.764× (Δ 0.015) |
| exceptions | 1.256× (Δ 0.006) | 1.583× (Δ 0.018) | failed | 0.940× (Δ 0.028) |
| fmt | 1.844× (Δ 0.090) | 2.162× (Δ 0.072) | 1.003× (Δ 0.051) | 0.908× (Δ 0.006) |
| sort | 1.257× (Δ 0.152) | 0.653× (Δ 0.109) | 0.452× (Δ 0.064) | 0.960× (Δ 0.052) |
| interp | 1.863× (Δ 0.031) | 1.031× (Δ 0.010) | 0.384× (Δ 0.012) | 0.900× (Δ 0.019) |
| held | 1.928× (Δ 0.009) | 1.356× (Δ 0.038) | failed | 1.017× (Δ 0.007) |
| aio | 0.399× (Δ 0.006) | 0.508× (Δ 0.019) | failed | 1.011× (Δ 0.047) |
| bytearray | 1.164× (Δ 0.026) | 0.930× (Δ 0.015) | failed | 0.753× (Δ 0.032) |
| floats | 1.272× (Δ 0.031) | 2.751× (Δ 0.084) | 0.841× (Δ 0.027) | 1.010× (Δ 0.008) |

[M] micro-monty leads CPython in both runs on `startup`, `fib`, `loop`,
`dict`, `json`, `closure` and `aio`. It trails in both on `str`, `classes`,
`generators`, `exceptions`, `fmt`, `sort`, `interp`, `held`, `bytearray`
and `floats`. `sort` had the largest absolute median movement on every
engine, so its exact ratios are less repeatable than the others.

## Run B: median / absolute A–B median difference in ms [M]

| Program | CPython | QuickJS | Monty | micro-monty main | v0.0.3 |
|---|---:|---:|---:|---:|---:|
| startup | 13.174 / 0.090 | 2.822 / 0.048 | 3.409 / 0.160 | 2.395 / 0.074 | 2.424 / 0.060 |
| fib | 35.893 / 0.833 | 22.492 / 0.599 | 112.410 / 4.773 | 27.007 / 1.560 | 26.369 / 0.959 |
| loop | 229.769 / 6.639 | 72.738 / 2.558 | 250.780 / 4.500 | 80.078 / 2.851 | 78.880 / 1.343 |
| dict | 138.926 / 9.917 | 131.860 / 7.952 | 193.085 / 7.767 | 131.780 / 3.831 | 129.216 / 5.087 |
| str | 48.827 / 0.749 | 39.106 / 0.529 | 72.512 / 0.267 | 51.572 / 0.432 | 51.946 / 0.271 |
| json | 196.492 / 4.396 | 218.936 / 8.092 | 234.184 / 5.119 | 111.971 / 1.738 | 110.055 / 0.965 |
| closure | 90.931 / 0.565 | 38.944 / 0.131 | 193.718 / 1.189 | 49.851 / 0.124 | 49.618 / 0.269 |
| classes | 98.527 / 3.545 | 86.379 / 1.155 | 472.635 / 12.887 | 106.376 / 1.748 | 104.141 / 3.709 |
| generators | 90.656 / 0.937 | 108.901 / 1.808 | failed | 145.231 / 0.294 | 186.360 / 4.107 |
| exceptions | 79.783 / 2.095 | 62.893 / 2.081 | failed | 100.698 / 2.146 | 104.015 / 5.406 |
| fmt | 106.452 / 0.837 | 89.304 / 2.203 | 196.182 / 1.059 | 186.654 / 11.155 | 206.837 / 10.997 |
| sort | 127.333 / 30.504 | 258.886 / 45.189 | 362.823 / 76.428 | 140.716 / 57.735 | 155.084 / 51.695 |
| interp | 96.784 / 4.394 | 175.992 / 6.781 | 462.585 / 27.877 | 183.297 / 5.211 | 199.427 / 10.003 |
| held | 133.373 / 8.632 | 194.267 / 7.628 | failed | 256.001 / 17.807 | 253.457 / 15.726 |
| aio | 161.241 / 10.475 | 129.783 / 5.278 | failed | 63.491 / 5.102 | 65.877 / 1.964 |
| bytearray | 86.518 / 5.618 | 108.936 / 6.401 | failed | 102.955 / 4.321 | 131.187 / 11.312 |
| floats | 120.428 / 3.982 | 56.071 / 1.467 | 183.749 / 4.514 | 149.514 / 8.762 | 149.159 / 7.525 |
