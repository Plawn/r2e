# r2e-mcp — lot M4: catalog, pagination, global registry

Scope: the frozen catalog (`catalog/{mod,family,view}.rs`), the `*/list`
pagination keys (`pagination.rs`) and the global member registry
(`global.rs`). The suites list and call these members all the time, but
several contracts were never asserted. Examples: what the `upsert_*` methods
return, `has_*` for an absent member, `is_empty` per family, the
`#[method]` refusals at boot, the tool descriptor rmcp looks up for SEP-2243
`Mcp-Param-*` header validation, the counts on the mount log line, and the
`filter_members` flag on registry members.

Run: `cargo mutants -p r2e-mcp` (all features, as `.cargo/mutants.toml`) on
the 68 mutants of this scope that the 2026-12-01 baseline reported as missed.

| | Missed |
|---|---|
| Before | 68 |
| After | 10 |

All remaining mutants are classified below. They are all equivalent: none is
a test gap, and no production bug was found.

The exact `--re` filters also matched 4 mutants outside this lot:
`request_log.rs:147` and `basic.rs:63/64/65`. The `basic.rs` ones are
killed by lot M1 (PR #191). `request_log.rs:147` belongs to lot M6.

## Tests added

| Mutant(s) | Test (target) |
|---|---|
| `catalog/mod.rs:87/98/101` (×7, `method_refusal`) | `methods::boot::a_notification_method_name_aborts_startup`, `…::directory_read_needs_the_skills_extension_to_allow_it`, `…::directory_read_is_served_once_the_skills_extension_allows_it`, `…::a_task_method_without_the_tasks_extension_aborts_startup`, `…::a_task_method_is_served_once_the_tasks_extension_is_declared` (server) |
| `catalog/mod.rs:476` `tool_wire` (×2), `family.rs:138` `wire` → `None` | `catalog::a_catalog_tool_schema_drives_param_header_validation`, `catalog::a_registry_tool_schema_drives_param_header_validation` (server) |
| `catalog/mod.rs:485/491/495/499` (×11, mount-line counts) | `catalog::the_mount_line_counts_every_catalog_family` (server) |
| `catalog/mod.rs:151/466` `filter` (×4), `family.rs:74/204` (×3) | `registry::*` (auth): `filter_members` on/off × member added before/after the mount |
| `catalog/mod.rs:159/167` `has_*_key` → `false` | `global::a_session_member_may_not_take_a_catalog_resource_or_prompt_key` (server) |
| `global.rs:248/267/355/379` `upsert_*` (×8), `global.rs:261` `add_prompt` | `global::upserts_report_whether_they_replaced_a_member` (server) |
| `global.rs:286/292` `has_*` → `true` | `global::membership_answers_no_for_an_absent_member` (server) |
| `global.rs:307/309/310` `is_empty` (×3) | `global::the_registry_is_empty_only_without_any_member_of_any_kind` (server) |
| `family.rs:248/256/258/272` (template shadowing) | `global::session_private_resources_templates_and_prompts_shadow_global_namesakes` (server); it now also asserts that a global template with no private namesake stays listed |
| `pagination.rs:32/38/44` `list_key` (×6), `family.rs:302/303` `same_members` | `global::swapping_a_member_at_constant_length_invalidates_the_cursor` (server) |
| `view.rs:103/109` `\|\|`→`&&` (`Changed::any`/`or`) | `global::every_added_global_template_notifies_resources_list_changed`, `global::a_session_private_resource_notifies_resources_list_changed` (server) |

## Remaining (10), all equivalent

- `family.rs:126` `Family::len` → `0` / `1` and `family.rs:263`
  `TemplateFamily::len` → `0` / `1` (×4). `len` is only used as a
  `Vec::with_capacity` hint when merging the view and registry lists. A wrong
  capacity changes allocation, not the result.
- `family.rs:130` `Family::is_empty` → `false` and `family.rs:267`
  `TemplateFamily::is_empty` → `false` (×2). They select the fast path in
  `session/access.rs` (no registry members: return the view list as is).
  Forcing `false` takes the merge path, which merges an empty registry into
  the same list.
- `view.rs:40` `same_as` → `false` and `view.rs:41` `same` → `false`. They
  short-circuit the per-session diff when nothing moved. Without them the
  diff is computed in full, comes out empty, and nothing is notified.
- `view.rs:63` `grouped` → `true`. It only marks a member as subject to the
  per-session group switch. `registry_diff` flips nothing for a member whose
  group is never toggled, so the notification set is the same.
- `view.rs:103` `Changed::any` → `true`. `notify` then goes on with an empty
  `Changed`, sends no `list_changed` notification and returns. The early
  return is only an optimisation.
