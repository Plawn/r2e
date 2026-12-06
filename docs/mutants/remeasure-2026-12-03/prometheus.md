# Lot P1 — r2e-prometheus

Baseline (re-measure run 46878474115): **25 missed, 0 timeouts**.
After this lot (local, `cargo mutants -p r2e-prometheus`, all features):
**101 mutants: 76 caught, 22 unviable, 3 missed — all equivalent.**

## Killed (22)

| Site | Mutant(s) | Test |
|---|---|---|
| `lib.rs:171` `PrometheusRegistry::register` → `Ok(())` | 1 | `plugin::the_registry_bean_registers_on_the_global_registry` (the collector shows up in `gather()`; a duplicate is an `Err`) |
| `lib.rs:182` `PrometheusRegistry::inner` → leaked default | 1 | same test (`ptr::eq` with `registry()`) |
| `lib.rs:358` `unset_empty_exclusions` → `()` | 1 | `plugin::an_empty_builder_exclusion_list_lets_the_file_supply_one` |
| `lib.rs:374/395/401/411/420/451` builder setters → `Default` | 6 | `plugin::builder_setters_land_in_the_explicit_tier`, `plugin::preset_constructor_sits_below_the_file` |
| `facade.rs:100` `MetricsFacadeRecorder::describe` → `()` | 1 | `facade::facade_plugin_records_http_metrics_into_the_apps_recorder` now checks the `# HELP` descriptions |
| `facade.rs:244/262/268/275` facade preset/setters → `Default` | 4 | `facade::builder_setters_land_in_their_tier` |
| `handler.rs:6` `metrics_handler` | 4 | `plugin::the_metrics_endpoint_serves_the_text_exposition` (content type + body) |
| `metrics.rs:135/141` `status_label` | 3 | `layer::the_status_label_is_the_numeric_status_code` |
| `worker.rs:177` `desc` → `vec![]` | 1 | `worker_collector::describes_every_series_it_collects` |

The builder tests read the plugin's layered config through two new hidden
accessors, `Prometheus::into_parts` and `MetricsFacade::into_layered`. Booting
the plugin to observe them would write the process-global metrics singleton,
which is one-shot.

## Equivalent (3)

- `lib.rs:261` `Prometheus::builder` → `Default::default()`: the body *is*
  `PrometheusBuilder::default()`.
- `facade.rs:249` `MetricsFacade::builder` → `Default::default()`: same
  (`MetricsFacadeBuilder::default()`).
- `worker.rs:131` `<` → `<=` in `WorkerCollector::refresh`: when the lengths are
  equal, `resize` to the same length is a no-op.
