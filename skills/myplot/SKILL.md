---
name: myplot
description: Drive the MyPlot waveform workbench from the shell. Use whenever a task involves MyPlot recordings (`.csv`/`.xlsx`/`.parquet`, `~/.cache/myplot`, `session.json`) or asks for temperature compensation, cumulative comparison against weighed amounts, correlation, deviation, steady-state/zero-drift, cleaning or CSV export of a measurement series — either by steering the running desktop app over its Unix-socket control channel, or fully headless when no GUI is up.
---

# MyPlot

MyPlot is a GPUI desktop waveform workbench (`myplot-desktop`) plus a CLI (`myplot-cli`)
that can either steer the live app or run the same pipeline without it.

Two modes, one command surface:

| Mode | When | Entry |
| --- | --- | --- |
| **Live** | The desktop app is running | `myplot-cli ctl …` over `$XDG_RUNTIME_DIR/myplot/current.sock` |
| **Headless** | No app, or the app refuses to start | `myplot-cli preview/ingest/clean/calc/…` |

Choose by probing once — never assume the app is up:

```bash
myplot-cli ctl ping
# {"id":"cli","ok":true,"event":{"event":"pong","version":"0.1.0","pid":12345}}
```

* `"ok": true` with `"event":"pong"` → live mode. The reply carries the PID; the socket
  belongs to that one instance.
* connection refused / no socket → headless mode. Do not launch the GUI just to run a
  calculation; the CLI computes the same numbers offline.

## Live mode: standard flow

```bash
# 1. What is loaded right now (sources, segments, columns, viewport, work window)
myplot-cli ctl get-session

# 2. "See" a waveform: statistics + M4-sampled points, no plotting needed.
#    <col_id> is a key of that source's `visible_columns`, copied verbatim with its unit
#    suffix ("Density (kg/m3)"), not the bare CSV column name.
myplot-cli ctl query-series <source_id> "Density (kg/m3)" --start <ms> --end <ms> --max-points 200

# 3. Non-destructive cleaning
myplot-cli ctl apply-cleaning <source_id> --json '{"steps":[{"id":"bounds","enabled":true,"label":"剔除负值","op":{"type":"bounds_filter","column":"Ramp","min":0.0,"max":null,"action":"set_null"}}]}'

# 4. Move the viewport / pin the work window (this is what the user sees)
myplot-cli ctl set-window --start 1700000000000 --end 1700003600000

# 5. Calculate; the reply is a full `CalcResult`. Field shapes are in "JSON bodies" below.
myplot-cli ctl run-calc --json '{"calc_type":"stability","series_list":[{"kind":"source_column","source_id":"<source_id>","col_id":"<col_id>"}],"work_window":null,"trend_overlay":true}'
# A long request is easier from a file:  myplot-cli ctl raw --file request.json

# 6. Export
myplot-cli ctl export-csv <source_id> /tmp/cleaned.csv

# 7. Fold a second recording of the SAME device into one logical source (extra segment).
#    <target_idx>/<donor_idx> are positions in `get-session`'s sources[]; the donor
#    source disappears afterwards and every recording keeps its own raw file.
myplot-cli ctl merge-sources 0 1
# {"id":"cli","ok":true,"event":{"event":"sources_merged","source_id":"src_…",
#  "segments":2,"aligned_columns":4,"moved_segments":1}}
```

`myplot-cli ctl raw --json '<IpcCommand>'` (or `--file`, or stdin) is the escape hatch:
any command the typed subcommands do not cover yet.

Live-mode rules:

* Mutating commands repaint the canvas automatically (the app polls a wake flag every
  70 ms). Never ask the user to click anything after a mutation.
* `ping`, `get-session`, `query-series`, `preview-file` are read-only and never move the
  user's viewport or selection.
* Every reply is `{ "id": …, "ok": true|false, "event": { "event": "<tag>", … } }`.
  `ok: false` carries `error` and no event. Tags are `pong`, `session`, `preview`,
  `source_imported`, `cleaning_applied`, `calc_completed`, `series_data`, `ack`.

## Headless mode: standard flow

```bash
myplot-cli preview data.csv                 # header/time-column detection + first rows
myplot-cli ingest data.csv                  # → ~/.cache/myplot/raw/<fingerprint>.parquet
myplot-cli clean data.csv --pipeline-json pipeline.json
myplot-cli calc --session session.json --request request.json
myplot-cli plugin-list
myplot-cli archive session.json --out /tmp/bundle
```

`ingest` and `clean` print the `SourceMeta` JSON that a later `calc --request` needs.
Accepted inputs are `.csv`/`.tsv`/`.xlsx`/`.parquet` — MyPlot has no DOCX/PPTX/PDF reader,
so convert those before handing them over.

## JSON bodies

Requests and pipelines are plain serde structs of `myplot-contract`. Two tags carry the
shape: `CalcRequest` is internally tagged by **`calc_type`**, `SeriesKey` by **`kind`**,
`CalcInput` by **`input_kind`**, and `CleaningOp` by **`type`**. Unknown fields are an
error, so copy these fields exactly.

`SeriesKey` — a live/derived column, never a bare name:

```json
{ "kind": "source_column", "source_id": "src_1", "col_id": "Mass" }
{ "kind": "derived", "run_id": "dr_...", "col_id": "net" }
```

Temperature compensation:

```json
{ "calc_type": "temp_comp",
  "mode": "fit_coefficients",
  "degree": "linear",
  "temp_input": { "input_kind": "curve", "series": { "kind": "source_column", "source_id": "src_1", "col_id": "Temp" }, "label": "Temp" },
  "signal_input": { "input_kind": "curve", "series": { "kind": "source_column", "source_id": "src_1", "col_id": "Mass" }, "label": "Mass" },
  "ref_temp": null,
  "known_coeffs": [],
  "work_window": null }
```

`mode` is `fit_coefficients` or `apply_known`; `degree` is `linear` or `quadratic`.
Replay a finished fit by sending `apply_known` with `known_coeffs` = the previous
result's `coefficients` (`[d, k1]` or `[d, k1, k2]`). `Manual` input instead of `curve`
looks like `{"input_kind":"manual","label":"a","points":[{"x":45.0,"y":0.02,"label":null}, …]}`.

Cumulative comparison against weighed amounts:

```json
{ "calc_type": "cum_compare",
  "test_series": { "kind": "source_column", "source_id": "src_1", "col_id": "MassFlow" },
  "measure_mode": "trapezoidal_integral",
  "time_divisor_secs": 3600.0,
  "ignore_negative": true,
  "ref_series": null,
  "ref_measure_mode": "cumulative_diff",
  "ref_time_divisor_secs": 1.0,
  "segments": [ { "id": "seg1", "name": "接料 1", "t_start_ms": 1700000000000,
                  "t_end_ms": 1700000600000, "manual_ref_value": 12.4 } ],
  "calibration_fit": "linear" }
```

`measure_mode` is `trapezoidal_integral` or `cumulative_diff`; `calibration_fit` is
`linear`, `quadratic` or `null`. Two or more segments with `manual_ref_value` enable the
calibration fit. `time_divisor_secs` converts the rate unit into the weighed unit
(3600 for kg/h → kg, 60 for kg/min, 1 for kg/s).

Steady state / zero drift:

```json
{ "calc_type": "stability",
  "series_list": [ { "kind": "source_column", "source_id": "src_1", "col_id": "Mass" } ],
  "work_window": null,
  "trend_overlay": true }
```

Also available: `"calc_type":"correlation"` (`series_list`, `method`: `pearson`|`spearman`,
`work_window`) and `"calc_type":"deviation"` (`test_series`, `ref_series`, `deadzone_eps`,
`tolerance_pct`, `work_window`). Every request takes `work_window` as
`{"t_start_ms":…,"t_end_ms":…}` or `null` for the full series.

`CalcResult` returns `metrics` (label/value/tone), `badge`, `derived_layers`, `warnings`
and — when the run produced a fit — `coefficients` = `[d, k1, k2]`.

A cleaning pipeline (non-destructive, applied in order):

```json
{ "steps": [ { "id": "bounds", "enabled": true, "label": "剔除负值",
               "op": { "type": "bounds_filter", "column": "Ramp",
                       "min": 0.0, "max": null, "action": "set_null" } } ] }
```

## Time and segments (get this right before reading numbers)

* All times in IPC and JSON are **display-clock epoch milliseconds**, i.e. raw time plus
  `segment.display_offset_ms` plus `source.offset_ms`. `query-series` speaks this clock,
  and `get-session` reports each source's `offset_ms` and each segment's offsets.
* `IpcCommand::AttachSegment` (the import dialog's 「拼接为分段」, `myplot-cli ctl raw` only)
  adds ONE recording to a source; `merge-sources` (the dock's 「合并为分段」) folds a whole
  source into another one. Both keep every recording as its own raw file and align columns by
  normalized parameter name. After `merge-sources` the target's cleaning pipeline is what runs
  on all segments — the donor's steps are dropped — and `sources[]` indices shift, so re-run
  `get-session` before any further index-based call.
* One source may hold several recording **segments** (separate raw Parquet files, never
  merged). `get-session` lists them as `segments[]` with their own `raw_t_start_ms`,
  `segment_id` and `display_offset_ms`. Curves break at the seam: a spliced series carries
  one gap row and integration/differentiation restart there. Do not "smooth over" a seam
  when interpreting a cumulative result.

## Safety

* **Never hand-edit anything under `~/.cache/myplot/raw/` or `.../cleaned/`.** Those
  Parquet files are content-addressed caches of the user's raw data; editing them
  corrupts every session that shares a fingerprint. Produce new columns through
  `apply-cleaning` / `run-calc` instead.
* Cleaning and calculations add derived columns and layers; they never mutate the
  original recording. Deleting a derived layer is always safe and reversible by rerunning.
* Before a destructive-looking action (closing a source, clearing result cards), say what
  will be lost and let the user confirm; there is no undo stack.
* A refusal is information: an `Ack` with an error, or a `CalcResult` with `warnings`, is
  the app telling you the input was not usable — report it rather than retrying blindly.

## Pitfalls

* The root `cargo run` fails by design (two binaries): use
  `cargo run --release -p myplot-desktop`. Long builds must be backgrounded; a foreground
  shell call is killed after two minutes.
* `myplot-cli ctl --socket <path> <action>`: `--socket` belongs to `ctl`, before the action.
* `col_id` is the column key exactly as `get-session` shows it under `visible_columns`
  (`"Density (kg/m3)"`, unit included). Passing the bare name (`Density`) matches nothing
  and the call comes back `ok: false, error: "区间内没有采样点"`.
* `myplot-cli` and `myplot-desktop` must come from the same build; a stale `myplot-cli`
  binary fails to parse a newer session with a confusing `missing field … at line 1`.
