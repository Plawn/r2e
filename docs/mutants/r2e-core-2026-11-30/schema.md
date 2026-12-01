# r2e-core — lot 7a: OpenAPI schema contracts

Scope: the static OpenAPI tables r2e-core declares for its own types —
`web/body_schema.rs` (`RequestBodySchema` / `ResponseBodySchema` impls),
`error/schema.rs` (`ErrorSchema` defaults, `ErrorSchemaInfo` capture), the
`web/params.rs` schema probes and `di/meta.rs` `param_schema_of`. The routes
macro and the OpenAPI builder read these verbatim, so a wrong entry is a
wrong spec, yet nothing asserted them directly.

Run: `cargo mutants -p r2e-core` (all features, as `.cargo/mutants.toml`) on
the 49 mutants of this scope the 2026-11-30 baseline reported as missed.

| | Missed |
|---|---|
| Before | 49 |
| After | 5 |

All 5 remaining are classified below; none is a test gap.

## Tests added

All in `r2e-core/tests/controller/schema_contracts.rs`.

| Mutant(s) | Test |
|---|---|
| `body_schema.rs:27` `Json<T>::body_schema` → None | `json_request_body_documents_its_schema_and_kinds` |
| `body_schema.rs:56/59` `Bytes` content type / kinds | `bytes_request_body_is_octet_stream` |
| `body_schema.rs:65/68` `String` content type / kinds | `string_request_body_is_text_plain` |
| `body_schema.rs:81` `Form<T>` content type | `form_request_body_is_urlencoded` |
| `body_schema.rs:96/99` `Multipart`, `:122` `multipart_kinds` | `multipart::multipart_request_body_is_form_data` |
| `body_schema.rs:108/111/114` `TypedMultipart<T>` | `multipart::typed_multipart_documents_the_form_schema` |
| `body_schema.rs:134` `Json<T>` response (openapi) | `json_response_is_application_json` |
| `body_schema.rs:159` `Cow<'static, str>` | `text_responses_are_text_plain` |
| `body_schema.rs:165` `Html<T>` | `html_response_is_text_html` |
| `body_schema.rs:171/177` `Bytes` / `Vec<u8>` | `binary_responses_are_octet_stream` |
| `body_schema.rs:204` `Sse<S>` | `sse_response_is_an_untyped_event_stream` |
| `body_schema.rs:221/227/233` tuple wrappers | `wrappers_document_their_body` |
| `schema.rs:39` default `body_schema_for` → `Some(..)` | `error_schema_defaults_add_nothing` |
| `schema.rs:115` `ErrorSchemaInfo::body_schema_for` (×3) | `info_falls_back_to_the_envelope_body`, `info_prefers_the_per_kind_body_and_keeps_none` |
| `schema.rs:121` `ErrorSchemaInfo::extra_statuses` (×3) | `info_carries_the_extra_statuses` |
| `schema.rs:127` `ErrorSchemaInfo::opaque_passthrough` → true / false | `info_carries_opaque_passthrough` |
| `params.rs:101` `__ParamSchemaProbe::param_schema` → None / `Some(Default)` | `params_probes::a_json_schema_type_has_an_inline_param_schema` |
| `params.rs:108` `__NoParamSchema::param_schema` → `Some(Default)` | `params_probes::a_type_without_json_schema_has_no_param_schema` |
| `meta.rs:358` `param_schema_of` → None / `Some(Default)`, `:362` delete `!` | `params_probes::param_schema_of_inlines_and_rejects_recursive_types` |

## Remaining (5)

### Equivalent (4)

- `error/schema.rs:46` `ErrorSchema::extra_statuses` default → `vec![]`
- `body_schema.rs:190` `StatusCode`, `:196` `Redirect` `response_contents` → `vec![]`
- `web/params.rs:84` `__NoParamsMeta::param_infos` → `vec![]`

Each body already is `Vec::new()`. The behaviour (empty for a type without
the trait / without a body) is still pinned by `error_schema_defaults_add_nothing`,
`bodyless_responses_document_no_content` and
`params_probes::a_type_without_params_metadata_has_no_param_infos`.

### Compiled out under `all_features` (1)

- `body_schema.rs:141` `Json<T>` response, `#[cfg(not(feature = "openapi"))]`
  impl → `vec![]`. The mutation run enables `openapi`, so this impl is not
  built. A default-features `cargo test` catches it through the
  `cfg(not(feature = "openapi"))` arm of `json_response_is_application_json`.
