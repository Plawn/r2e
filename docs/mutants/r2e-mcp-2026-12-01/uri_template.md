# r2e-mcp — lot M3: uri_template

Scope: `uri_template.rs`, the RFC 6570 reverse matcher behind resource
templates. The end-to-end resource suites only exercised `{var}`, `{+var}`
and `{?var}`. Several parts were never asserted: the fragment, label, path,
path-parameter and continuation operators, and the operator prefixes that end
a previous expansion. The duplicate-detection shape of named forms and the
exact parse errors weren't asserted either.

Run: `cargo mutants -p r2e-mcp` (all features, as `.cargo/mutants.toml`) on
the 23 mutants of this scope that the 2026-12-01 baseline reported as missed.
The line numbers are shifted by +1 from the baseline because of the added
`#[doc(hidden)]` line.

| | Missed |
|---|---|
| Before | 23 |
| After | 0 |

`UriTemplate` is now `#[doc(hidden)] pub`, re-exported from the crate root,
so the tests drive it directly instead of going through a full MCP exchange
for each case. This is not a user-facing API.

## Tests added

All in `r2e-mcp/tests/server/uri_template.rs` (target `server`).

| Mutant(s) | Test |
|---|---|
| `:46` `\|\|`→`&&` (empty/nested expression) | `empty_and_nested_expressions_are_rejected_as_such` |
| `:167` `\|\|`→`&&` (variable name) | `variable_names_must_be_non_empty_and_well_formed` |
| `:107` delete named arm of `shape` | `named_forms_are_shaped_by_their_names_positional_ones_by_arity` |
| `:210` `prefix` → `None`/`Some("xyzzy")`, delete arms `#` `;` `?` `&` | `an_operator_prefix_ends_the_previous_reserved_expansion` |
| `:212` delete arm `.` of `prefix` | `a_dot_prefix_ends_the_previous_simple_expansion` |
| `:145` guard `end <= window` → `true` | `a_prefix_past_the_window_is_no_match` |
| `:268` `==`→`!=` | `a_single_simple_variable_keeps_its_commas` |
| `:273` `==`→`!=` | `a_simple_list_needs_exactly_one_value_per_variable` |
| `:249` delete arm `#` of `capture` | `fragment_expansion_captures_after_the_hash` |
| `:251` delete arm `/`, `:288` (×2), `:293` `<=`→`>` | `path_segment_expansion_captures_each_segment` |
| `:250` delete arm `.`, `:290` guard (×2) | `label_expansion_is_optional_but_needs_its_dot` |
| `:252` / `:254` delete arms `;` / `&` | `path_parameter_and_continuation_expansions_capture_named_pairs` |

(Line numbers as in the baseline.)
