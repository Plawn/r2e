# r2e-mcp — lot M5: handler and route protocol

Scope: the rmcp `ServerHandler` bridge (`handler.rs`), the member call
contexts (`route.rs`), the raw tool result passthrough (`result.rs`), the
no-params dynamic members (`dynamic.rs`) and the MRTR request-state binding
(`mrtr.rs`). The suites go through the handler all the time, but some paths
were never crossed:

- the methods rmcp models itself (`tasks/update`, `tasks/cancel`,
  `resources/directory/read`) reaching their `#[method]` routes with their
  params;
- request extensions on resource, prompt, method and completion calls;
- a legacy subscription after its first update, and `resources/unsubscribe`;
- the per-family filter of a `subscriptions/listen` stream;
- the session teardown on `Drop`.

Run: `cargo mutants -p r2e-mcp` (all features, as `.cargo/mutants.toml`) on
the 39 mutants of this scope that the 2026-12-01 baseline reported as missed.

| | Missed |
|---|---|
| Before | 39 |
| After | 7 |

Of the 7 that remain, 2 are killed by lot M4 (PR #194) and 5 are
equivalent. None is a test gap, and no production bug was found.

The exact `--re` filters also matched 4 mutants outside this lot:
`request_log.rs:147` and `basic.rs:63/64/65`. The `basic.rs` ones are killed
by lot M1 (PR #191). `request_log.rs:147` belongs to lot M6.

## Tests added

All the tests below are in the `server` target. Most are in the new module
`tests/server/handler.rs`.

| Mutant(s) | Test |
|---|---|
| `handler.rs:940` `update_task`, `handler.rs:950` `cancel_task`, `handler.rs:1037` `encode_params` (×3) | `handler::task_methods_reach_their_routes_with_their_params`: sessionless requests from a client that declares the tasks extension. The params are well formed, so rmcp calls the typed handler methods rather than the custom-request fallback. |
| `handler.rs:922` `read_resource_directory` | `handler::directory_read_returns_the_routes_result` |
| `route.rs:362/518/671/873` `extension` → `None`, `route.rs:677` `MethodCall::identity` → `None` | `handler::every_member_call_sees_the_request_extensions` |
| `handler.rs:479` `!` deleted (`forward_legacy_updates`) | `handler::a_subscription_outlives_its_first_update` |
| `handler.rs:825` `unsubscribe` → `Ok(())` | `handler::an_unsubscribed_uri_gets_no_more_updates` |
| `handler.rs:505–521` `forward_list_changed` (×12) | `handler::a_listen_stream_relays_each_changed_family_once`. rmcp acknowledges the stream before the relay subscribes, so the test first adds tools until one change gets through. It then drains up to a prompt-change marker, makes one change per family, and expects exactly `[tools, resources, prompts]`. |
| `handler.rs:246` `Drop` → `()` | `handler::a_deleted_session_is_gone_even_while_a_handle_holds_it` |
| `route.rs:201` `&&`→`\|\|` (`ToolAnnotations::is_empty`) | `handler::a_lone_open_world_hint_is_advertised` |
| `result.rs:27` `CallToolResult` passthrough | `handler::a_hand_built_tool_result_is_sent_as_is` |
| `dynamic.rs:149` no-params `input_schema`, `dynamic.rs:449` → `vec![Default::default()]` | `handler::no_params_dynamic_members_keep_their_wire_shape` |
| `handler.rs:1047` `>`→`>=` (`completion_info`) | `completion::exactly_one_hundred_values_are_not_truncated`: exactly 100 values carry neither `total` nor `hasMore`. |
| `mrtr.rs:213` `>`→`==` (`canonical`) | `mrtr::a_state_tells_apart_arrays_whose_items_concatenate_alike`: a state sealed for `tags: [1,2]` refuses `tags: [12]`. |

## Remaining (7)

### Killed by lot M4 (2)

- `handler.rs:620` `get_tool` → `None` / `Some(Default::default())`. rmcp
  looks up this descriptor to validate SEP-2243 `Mcp-Param-*` headers. The
  M4 tests `catalog::a_catalog_tool_schema_drives_param_header_validation`
  and `catalog::a_registry_tool_schema_drives_param_header_validation` kill
  them. They are still listed here because this branch does not have M4 yet.

### Equivalent (5)

- `dynamic.rs:449` `arguments` → `vec![]`. The original body is
  `Vec::new()`, so the mutant changes nothing.
- `route.rs:914` `Completions::empty` → `Default::default()`. The original
  body is `Completions::default()`, so the mutant changes nothing.
- `mrtr.rs:213` `>`→`>=` and `mrtr.rs:229` `>`→`>=`. With these, every array
  or object item gets a leading comma, including the first (`[,1,2]`,
  `{,"a":1}`). The encoding is still injective. The binding only compares
  the bytes encoded by the same server for the sealing round and the retry,
  so the format itself is never observable.
- `mrtr.rs:229` `>`→`<`. The object entries are no longer separated
  (`{"a":1"b":2}`). This is still injective: keys are JSON strings, values
  are canonical JSON, and both are self-delimiting tokens, so the entry
  boundaries can still be recovered. This differs from `213` `==`, which
  writes a single comma before the first array item and none between items.
  Adjacent numbers there do merge (`[1,2]` and `[12]` both give `[,12]`), and
  the test above now kills that mutant.
