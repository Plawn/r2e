use r2e_core::di::meta::{ParamInfo, ParamLocation, RequestBody, ResponseContent, RouteInfo};
use r2e_core::RejectionKind;
use r2e_openapi::{build_spec, OpenApiConfig};
use serde_json::{json, Value};

// ── Helpers ─────────────────────────────────────────────────────────────────

fn default_config() -> OpenApiConfig {
    OpenApiConfig::new("Test API", "0.1.0")
}

/// A documented body: `content_type` with an optional `(component, schema)`.
fn body(content_type: &str, schema: Option<(String, Value)>) -> RequestBody {
    RequestBody {
        content_type: content_type.to_string(),
        schema,
        required: true,
    }
}

/// An `application/json` body with a named component schema (what
/// `Json<T>: RequestBodySchema` yields).
fn json_body(name: &str, schema: Value) -> RequestBody {
    body("application/json", Some((name.to_string(), schema)))
}

/// What `Json<T>: ResponseBodySchema` yields.
fn json_response(name: &str, schema: Value) -> Vec<ResponseContent> {
    vec![ResponseContent::json(Some((name.to_string(), schema)))]
}

fn route(method: &str, path: &str, operation_id: &str) -> RouteInfo {
    RouteInfo {
        path: path.to_string(),
        method: method.to_string(),
        operation_id: operation_id.to_string(),
        summary: None,
        description: None,
        request_body: None,
        request_body_unmapped: None,
        response_status: 200,
        response_unmapped: None,
        response_contents: Vec::new(),
        params: vec![],
        roles: vec![],
        tag: None,
        deprecated: false,
        rejection_kinds: vec![],
        error_schema: None,
    }
}

// ── Phase 3: Spec Generation (build_spec) ───────────────────────────────────

#[test]
fn empty_spec() {
    let spec = build_spec(&default_config(), &[]);
    assert!(spec["paths"].as_object().unwrap().is_empty());
    assert_eq!(spec["openapi"], "3.1.0");
    assert_eq!(spec["info"]["title"], "Test API");
}

#[test]
fn spec_has_openapi_version() {
    let spec = build_spec(&default_config(), &[]);
    assert_eq!(spec["openapi"], "3.1.0");
}

#[test]
fn spec_has_info() {
    let config = OpenApiConfig::new("My Service", "2.0.0");
    let spec = build_spec(&config, &[]);
    assert_eq!(spec["info"]["title"], "My Service");
    assert_eq!(spec["info"]["version"], "2.0.0");
}

#[test]
fn spec_has_description() {
    let config = OpenApiConfig::new("API", "1.0.0").with_description("A test API");
    let spec = build_spec(&config, &[]);
    assert_eq!(spec["info"]["description"], "A test API");
}

#[test]
fn spec_without_description() {
    let spec = build_spec(&default_config(), &[]);
    assert!(spec["info"].get("description").is_none());
}

#[test]
fn single_get_route() {
    let routes = vec![route("GET", "/users", "list_users")];
    let spec = build_spec(&default_config(), &routes);

    let paths = spec["paths"].as_object().unwrap();
    assert!(paths.contains_key("/users"));

    let get_op = &spec["paths"]["/users"]["get"];
    assert_eq!(get_op["operationId"], "list_users");
}

#[test]
fn route_with_path_param() {
    let routes = vec![RouteInfo {
        params: vec![ParamInfo::new("id", ParamLocation::Path, "integer", true)],
        ..route("GET", "/users/{id}", "get_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let params = spec["paths"]["/users/{id}"]["get"]["parameters"]
        .as_array()
        .unwrap();
    assert_eq!(params.len(), 1);
    assert_eq!(params[0]["name"], "id");
    assert_eq!(params[0]["in"], "path");
    assert_eq!(params[0]["required"], true);
    assert_eq!(params[0]["schema"]["type"], "integer");
}

#[test]
fn route_with_query_param() {
    let routes = vec![RouteInfo {
        params: vec![ParamInfo::new("page", ParamLocation::Query, "integer", false)],
        ..route("GET", "/users", "list_users")
    }];
    let spec = build_spec(&default_config(), &routes);

    let params = spec["paths"]["/users"]["get"]["parameters"]
        .as_array()
        .unwrap();
    assert_eq!(params[0]["name"], "page");
    assert_eq!(params[0]["in"], "query");
    assert_eq!(params[0]["required"], false);
}

#[test]
fn route_with_request_body() {
    let routes = vec![RouteInfo {
        request_body: Some(json_body("CreateUser", json!({"type": "object"}))),
        ..route("POST", "/users", "create_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let req_body = &spec["paths"]["/users"]["post"]["requestBody"];
    assert_eq!(req_body["required"], true);
    assert_eq!(
        req_body["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CreateUser"
    );

    // Schema should be in components
    assert!(spec["components"]["schemas"]["CreateUser"].is_object());
}

#[test]
fn route_with_request_body_schema() {
    let schema = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" }
        }
    });
    let routes = vec![RouteInfo {
        request_body: Some(json_body("CreateUser", schema.clone())),
        ..route("POST", "/users", "create_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let component_schema = &spec["components"]["schemas"]["CreateUser"];
    assert_eq!(component_schema["type"], "object");
    assert_eq!(component_schema["properties"]["name"]["type"], "string");
}

#[test]
fn route_with_roles() {
    let routes = vec![RouteInfo {
        roles: vec!["admin".to_string()],
        ..route("DELETE", "/users/{id}", "delete_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let security = spec["paths"]["/users/{id}"]["delete"]["security"]
        .as_array()
        .unwrap();
    assert_eq!(security.len(), 1);
    assert_eq!(security[0]["bearerAuth"], json!(["admin"]));
}

#[test]
fn multiple_routes_same_path() {
    let routes = vec![
        route("GET", "/users", "list_users"),
        route("POST", "/users", "create_user"),
    ];
    let spec = build_spec(&default_config(), &routes);

    let path = spec["paths"]["/users"].as_object().unwrap();
    assert!(path.contains_key("get"));
    assert!(path.contains_key("post"));
}

#[test]
fn multiple_paths() {
    let routes = vec![
        route("GET", "/users", "list_users"),
        route("GET", "/roles", "list_roles"),
        route("GET", "/health", "health"),
    ];
    let spec = build_spec(&default_config(), &routes);

    let paths = spec["paths"].as_object().unwrap();
    assert_eq!(paths.len(), 3);
    assert!(paths.contains_key("/users"));
    assert!(paths.contains_key("/roles"));
    assert!(paths.contains_key("/health"));
}

#[test]
fn route_with_tag() {
    let routes = vec![RouteInfo {
        tag: Some("Users".to_string()),
        ..route("GET", "/users", "list_users")
    }];
    let spec = build_spec(&default_config(), &routes);

    let tags = spec["paths"]["/users"]["get"]["tags"].as_array().unwrap();
    assert_eq!(tags, &[json!("Users")]);
}

#[test]
fn route_with_summary() {
    let routes = vec![RouteInfo {
        summary: Some("List all users".to_string()),
        ..route("GET", "/users", "list_users")
    }];
    let spec = build_spec(&default_config(), &routes);
    assert_eq!(spec["paths"]["/users"]["get"]["summary"], "List all users");
}

#[test]
fn route_without_params_has_no_parameters_key() {
    let routes = vec![route("GET", "/users", "list_users")];
    let spec = build_spec(&default_config(), &routes);
    assert!(spec["paths"]["/users"]["get"].get("parameters").is_none());
}

#[test]
fn route_without_roles_has_no_security_key() {
    let routes = vec![route("GET", "/users", "list_users")];
    let spec = build_spec(&default_config(), &routes);
    assert!(spec["paths"]["/users"]["get"].get("security").is_none());
}

#[test]
fn spec_has_security_schemes() {
    let spec = build_spec(&default_config(), &[]);
    let bearer = &spec["components"]["securitySchemes"]["bearerAuth"];
    assert_eq!(bearer["type"], "http");
    assert_eq!(bearer["scheme"], "bearer");
    assert_eq!(bearer["bearerFormat"], "JWT");
}

#[test]
fn responses_present_without_auth() {
    let routes = vec![route("GET", "/users", "list_users")];
    let spec = build_spec(&default_config(), &routes);

    let responses = &spec["paths"]["/users"]["get"]["responses"];
    assert!(responses["200"].is_object());
    // No 401/403 without the auth rejection kinds
    assert!(responses.get("401").is_none());
    assert!(responses.get("403").is_none());
}

// ── Phase 4: Schema Sanitization ────────────────────────────────────────────

#[test]
fn ref_rewrite_definitions_to_components() {
    let schema = json!({
        "type": "object",
        "properties": {
            "role": { "$ref": "#/$defs/Role" }
        }
    });
    let routes = vec![RouteInfo {
        request_body: Some(json_body("User", schema)),
        ..route("POST", "/users", "create_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let user_schema = &spec["components"]["schemas"]["User"];
    assert_eq!(
        user_schema["properties"]["role"]["$ref"],
        "#/components/schemas/Role"
    );
}

#[test]
fn additional_properties_true_removed() {
    // schemars 1.x no longer emits `additionalProperties: true`, but if a
    // schema happens to include it, it passes through unchanged. Verify the
    // builder doesn't strip arbitrary keys.
    let schema = json!({
        "type": "object",
        "additionalProperties": true,
        "properties": {
            "name": { "type": "string" }
        }
    });
    let routes = vec![RouteInfo {
        request_body: Some(json_body("Data", schema)),
        ..route("POST", "/data", "create_data")
    }];
    let spec = build_spec(&default_config(), &routes);

    let data_schema = &spec["components"]["schemas"]["Data"];
    // additionalProperties is kept as-is (no special stripping in 3.1.0)
    assert_eq!(data_schema["additionalProperties"], json!(true));
}

#[test]
fn additional_properties_false_kept() {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "name": { "type": "string" }
        }
    });
    let routes = vec![RouteInfo {
        request_body: Some(json_body("Strict", schema)),
        ..route("POST", "/strict", "create_strict")
    }];
    let spec = build_spec(&default_config(), &routes);

    let strict_schema = &spec["components"]["schemas"]["Strict"];
    assert_eq!(strict_schema["additionalProperties"], json!(false));
}

#[test]
fn nested_ref_rewrite() {
    let schema = json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "items": { "$ref": "#/$defs/Item" }
            }
        }
    });
    let routes = vec![RouteInfo {
        request_body: Some(json_body("Order", schema)),
        ..route("POST", "/orders", "create_order")
    }];
    let spec = build_spec(&default_config(), &routes);

    let items_ref = &spec["components"]["schemas"]["Order"]["properties"]["items"]["items"]["$ref"];
    assert_eq!(items_ref, "#/components/schemas/Item");
}

#[test]
fn definitions_promoted_to_components() {
    let schema = json!({
        "type": "object",
        "properties": {
            "role": { "$ref": "#/$defs/Role" }
        },
        "$defs": {
            "Role": {
                "type": "string",
                "enum": ["admin", "user"]
            }
        }
    });
    let routes = vec![RouteInfo {
        request_body: Some(json_body("User", schema)),
        ..route("POST", "/users", "create_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    // $defs should be promoted to components/schemas
    let role = &spec["components"]["schemas"]["Role"];
    assert_eq!(role["type"], "string");
    assert_eq!(role["enum"], json!(["admin", "user"]));

    // User schema should not contain $defs key
    let user = &spec["components"]["schemas"]["User"];
    assert!(user.get("$defs").is_none());
}

#[test]
fn response_contents_document_every_media_type() {
    let completion = json!({
        "type": "object",
        "properties": { "role": { "$ref": "#/$defs/Role" } },
        "$defs": { "Role": { "type": "string", "enum": ["assistant"] } }
    });
    let routes = vec![RouteInfo {
        response_contents: vec![
            ResponseContent::json(Some(("Completion".to_string(), completion))),
            ResponseContent::event_stream(Some(("Chunk".to_string(), json!({ "type": "object" })))),
            ResponseContent::text(),
            ResponseContent::new("application/octet-stream", None),
        ],
        ..route("POST", "/chat", "chat")
    }];
    let spec = build_spec(&default_config(), &routes);

    let content = &spec["paths"]["/chat"]["post"]["responses"]["200"]["content"];
    assert_eq!(
        content["application/json"]["schema"],
        json!({ "$ref": "#/components/schemas/Completion" })
    );
    assert_eq!(
        content["text/event-stream"]["schema"],
        json!({ "$ref": "#/components/schemas/Chunk" })
    );
    assert_eq!(content["text/plain"]["schema"], json!({ "type": "string" }));
    assert_eq!(
        content["application/octet-stream"]["schema"],
        json!({ "type": "string", "format": "binary" })
    );

    // Schemas are registered, their `$defs` hoisted.
    let schemas = &spec["components"]["schemas"];
    assert_eq!(schemas["Role"]["enum"], json!(["assistant"]));
    assert!(schemas["Completion"].get("$defs").is_none());
    assert_eq!(schemas["Chunk"]["type"], "object");
}

#[test]
fn schema_key_stripped() {
    let schema = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "name": { "type": "string" }
        }
    });
    let routes = vec![RouteInfo {
        request_body: Some(json_body("Data", schema)),
        ..route("POST", "/data", "create_data")
    }];
    let spec = build_spec(&default_config(), &routes);

    let data_schema = &spec["components"]["schemas"]["Data"];
    assert!(data_schema.get("$schema").is_none());
}

// ── Phase 7: Validation Against OpenAPI Spec ────────────────────────────────

#[test]
fn generated_spec_is_valid_openapi_structure() {
    let routes = vec![
        RouteInfo {
            tag: Some("Users".to_string()),
            params: vec![ParamInfo::new("id", ParamLocation::Path, "integer", true)],
            ..route("GET", "/users/{id}", "get_user")
        },
        RouteInfo {
            request_body: Some(json_body(
                "CreateUser",
                json!({
                    "type": "object",
                    "properties": { "name": { "type": "string" } }
                }),
            )),
            ..route("POST", "/users", "create_user")
        },
    ];
    let config = OpenApiConfig::new("Full API", "1.0.0").with_description("Complete test");
    let spec = build_spec(&config, &routes);

    // Top-level keys
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec["info"].is_object());
    assert!(spec["paths"].is_object());
    assert!(spec["components"].is_object());

    // Serializes to valid JSON
    let json_str = serde_json::to_string_pretty(&spec).unwrap();
    let reparsed: Value = serde_json::from_str(&json_str).unwrap();
    assert_eq!(spec, reparsed);
}

#[test]
fn generated_spec_paths_non_empty() {
    let routes = vec![route("GET", "/health", "health_check")];
    let spec = build_spec(&default_config(), &routes);
    let paths = spec["paths"].as_object().unwrap();
    assert!(!paths.is_empty());
}

#[test]
fn generated_spec_components_present() {
    let routes = vec![RouteInfo {
        request_body: Some(json_body("Payload", json!({"type": "object"}))),
        ..route("POST", "/submit", "submit")
    }];
    let spec = build_spec(&default_config(), &routes);

    // The referenced schema exists in components
    assert!(spec["components"]["schemas"]["Payload"].is_object());

    // The $ref in the request body points to it
    let ref_path = spec["paths"]["/submit"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"]["$ref"]
        .as_str()
        .unwrap();
    assert_eq!(ref_path, "#/components/schemas/Payload");
}

#[test]
fn duplicate_body_types_not_duplicated() {
    let schema = json!({"type": "object", "properties": {"name": {"type": "string"}}});
    let routes = vec![
        RouteInfo {
            request_body: Some(json_body("User", schema.clone())),
            ..route("POST", "/users", "create_user")
        },
        RouteInfo {
            request_body: Some(json_body("User", schema)),
            ..route("PUT", "/users/{id}", "update_user")
        },
    ];
    let spec = build_spec(&default_config(), &routes);

    let schemas = spec["components"]["schemas"].as_object().unwrap();
    // Only one "User" schema even though two routes reference it
    assert_eq!(schemas.keys().filter(|k| *k == "User").count(), 1);
}

#[test]
fn schemaless_bodies_render_by_media_type() {
    // A `RequestBodySchema` with no schema (`Bytes`, `String`, raw
    // `Multipart`, …) is documented from its media type alone.
    let cases = [
        ("application/octet-stream", json!({"type": "string", "format": "binary"})),
        ("text/plain", json!({"type": "string"})),
        ("application/x-www-form-urlencoded", json!({"type": "object"})),
        ("application/vnd.custom", json!({})),
    ];
    for (content_type, expected) in cases {
        let routes = vec![RouteInfo {
            request_body: Some(body(content_type, None)),
            ..route("POST", "/submit", "submit")
        }];
        let spec = build_spec(&default_config(), &routes);
        assert_eq!(
            spec["paths"]["/submit"]["post"]["requestBody"]["content"][content_type]["schema"],
            expected,
            "{content_type}"
        );
        let bodyless = build_spec(&default_config(), &[route("POST", "/submit", "submit")]);
        assert_eq!(
            spec["components"], bodyless["components"],
            "{content_type}: no component schema expected"
        );
    }
}

#[test]
fn header_param_location() {
    let routes = vec![RouteInfo {
        params: vec![ParamInfo::new("X-Request-Id", ParamLocation::Header, "string", true)],
        ..route("GET", "/data", "get_data")
    }];
    let spec = build_spec(&default_config(), &routes);

    let params = spec["paths"]["/data"]["get"]["parameters"]
        .as_array()
        .unwrap();
    assert_eq!(params[0]["in"], "header");
    assert_eq!(params[0]["name"], "X-Request-Id");
}

#[test]
fn multiple_roles_in_security() {
    let routes = vec![RouteInfo {
        roles: vec!["admin".to_string(), "manager".to_string()],
        ..route("DELETE", "/users/{id}", "delete_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let security = &spec["paths"]["/users/{id}"]["delete"]["security"][0]["bearerAuth"];
    assert_eq!(security, &json!(["admin", "manager"]));
}

// ── New feature tests ───────────────────────────────────────────────────────

#[test]
fn response_schema_in_spec() {
    let schema = json!({
        "type": "object",
        "properties": {
            "id": { "type": "integer" },
            "name": { "type": "string" }
        }
    });
    let routes = vec![RouteInfo {
        response_contents: json_response("User", schema.clone()),
        ..route("GET", "/users/{id}", "get_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let resp = &spec["paths"]["/users/{id}"]["get"]["responses"]["200"];
    assert_eq!(
        resp["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/User"
    );

    // Schema should be in components
    let user_schema = &spec["components"]["schemas"]["User"];
    assert_eq!(user_schema["type"], "object");
    assert_eq!(user_schema["properties"]["name"]["type"], "string");
}

#[test]
fn response_204_has_no_content_block() {
    let routes = vec![RouteInfo {
        response_status: 204,
        response_unmapped: None,
        response_contents: Vec::new(),
        ..route("DELETE", "/users/{id}", "delete_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let resp = &spec["paths"]["/users/{id}"]["delete"]["responses"]["204"];
    assert_eq!(resp["description"], "No content");
    assert!(resp.get("content").is_none());
}

#[test]
fn status_201_is_described_as_created() {
    let routes = vec![RouteInfo {
        response_status: 201,
        response_contents: json_response("User", json!({"type": "object"})),
        ..route("POST", "/users", "create_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let responses = &spec["paths"]["/users"]["post"]["responses"];
    assert!(responses.get("201").is_some());
    assert_eq!(responses["201"]["description"], "Created");
}

#[test]
fn status_override() {
    let routes = vec![RouteInfo {
        response_status: 202,
        response_unmapped: None,
        response_contents: Vec::new(),
        ..route("POST", "/jobs", "create_job")
    }];
    let spec = build_spec(&default_config(), &routes);

    let responses = &spec["paths"]["/jobs"]["post"]["responses"];
    assert!(responses.get("202").is_some());
    assert_eq!(responses["202"]["description"], "Successful response");
}

#[test]
fn no_401_403_without_auth() {
    let routes = vec![RouteInfo {
        rejection_kinds: vec![],
        error_schema: None,
        ..route("GET", "/public", "public_endpoint")
    }];
    let spec = build_spec(&default_config(), &routes);

    let responses = &spec["paths"]["/public"]["get"]["responses"];
    assert!(responses.get("401").is_none());
    assert!(responses.get("403").is_none());
}

#[test]
fn auth_route_has_401_403() {
    let routes = vec![RouteInfo {
        rejection_kinds: vec![RejectionKind::Unauthenticated, RejectionKind::Forbidden],
        error_schema: None,
        roles: vec!["admin".to_string()],
        ..route("GET", "/admin", "admin_endpoint")
    }];
    let spec = build_spec(&default_config(), &routes);

    let responses = &spec["paths"]["/admin"]["get"]["responses"];
    assert!(responses["401"].is_object());
    assert_eq!(responses["401"]["description"], "Unauthorized");
    assert!(responses["403"].is_object());
    assert_eq!(responses["403"]["description"], "Forbidden");
}

#[test]
fn deprecated_flag_in_spec() {
    let routes = vec![RouteInfo {
        deprecated: true,
        ..route("GET", "/v1/users", "list_users_v1")
    }];
    let spec = build_spec(&default_config(), &routes);

    assert_eq!(spec["paths"]["/v1/users"]["get"]["deprecated"], json!(true));
}

#[test]
fn non_deprecated_has_no_deprecated_key() {
    let routes = vec![route("GET", "/users", "list_users")];
    let spec = build_spec(&default_config(), &routes);

    assert!(spec["paths"]["/users"]["get"].get("deprecated").is_none());
}

#[test]
fn optional_request_body() {
    let routes = vec![RouteInfo {
        request_body: Some(RequestBody {
            required: false,
            ..json_body("PatchUser", json!({"type": "object"}))
        }),
        ..route("PATCH", "/users/{id}", "patch_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    let req_body = &spec["paths"]["/users/{id}"]["patch"]["requestBody"];
    assert_eq!(req_body["required"], false);
}

#[test]
fn route_with_description() {
    let routes = vec![RouteInfo {
        summary: Some("List all users".to_string()),
        description: Some("Returns a paginated list of active users.".to_string()),
        ..route("GET", "/users", "list_users")
    }];
    let spec = build_spec(&default_config(), &routes);

    assert_eq!(spec["paths"]["/users"]["get"]["summary"], "List all users");
    assert_eq!(
        spec["paths"]["/users"]["get"]["description"],
        "Returns a paginated list of active users."
    );
}

#[test]
fn response_schema_ref_rewrite() {
    let schema = json!({
        "type": "object",
        "properties": {
            "role": { "$ref": "#/$defs/Role" }
        },
        "$defs": {
            "Role": {
                "type": "string",
                "enum": ["admin", "user"]
            }
        }
    });
    let routes = vec![RouteInfo {
        response_contents: json_response("User", schema),
        ..route("GET", "/users/{id}", "get_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    // $ref should be rewritten
    let user_schema = &spec["components"]["schemas"]["User"];
    assert_eq!(
        user_schema["properties"]["role"]["$ref"],
        "#/components/schemas/Role"
    );

    // $defs should be promoted
    let role = &spec["components"]["schemas"]["Role"];
    assert_eq!(role["type"], "string");
}

// ── Schema Registry Integration ─────────────────────────────────────────────

#[test]
fn registry_schema_appears_in_spec() {
    let config = OpenApiConfig::new("Test", "1.0.0").with_raw_schema(
        "WsMessage",
        json!({
            "type": "object",
            "properties": {
                "event": { "type": "string" },
                "data": { "type": "object" }
            }
        }),
    );
    let spec = build_spec(&config, &[]);
    let ws = &spec["components"]["schemas"]["WsMessage"];
    assert_eq!(ws["type"], "object");
    assert_eq!(ws["properties"]["event"]["type"], "string");
}

#[test]
fn non_object_schema_is_inserted_verbatim() {
    // JSON Schema allows a boolean/scalar to stand in as a whole schema. Such a
    // value is not an object, so `insert_schema` skips the `$schema`/`$defs`
    // grooming and stores it as-is. Exercises the `as_object_mut() == None` path.
    let config = OpenApiConfig::new("Test", "1.0.0")
        .with_raw_schema("AnyValue", json!(true))
        .with_raw_schema("Scalar", json!(42));
    let spec = build_spec(&config, &[]);

    assert_eq!(spec["components"]["schemas"]["AnyValue"], json!(true));
    assert_eq!(spec["components"]["schemas"]["Scalar"], json!(42));
}

#[test]
fn registry_schema_defs_are_promoted() {
    let config = OpenApiConfig::new("Test", "1.0.0").with_raw_schema(
        "Parent",
        json!({
            "type": "object",
            "properties": {
                "child": { "$ref": "#/$defs/Child" }
            },
            "$defs": {
                "Child": { "type": "object", "properties": { "v": { "type": "string" } } }
            }
        }),
    );
    let spec = build_spec(&config, &[]);

    // $defs should be promoted to components/schemas
    let child = &spec["components"]["schemas"]["Child"];
    assert_eq!(child["type"], "object");

    // $ref should be rewritten
    let parent = &spec["components"]["schemas"]["Parent"];
    assert_eq!(
        parent["properties"]["child"]["$ref"],
        "#/components/schemas/Child"
    );
}

#[test]
fn defs_references_inside_arrays_are_rewritten() {
    // `anyOf` / `oneOf` / `allOf` and tuple `prefixItems` hold their `$ref`s
    // in arrays: the rewrite must reach into them too.
    let config = OpenApiConfig::new("Test", "1.0.0").with_raw_schema(
        "Shape",
        json!({
            "anyOf": [
                { "$ref": "#/$defs/Circle" },
                { "$ref": "#/$defs/Square" }
            ],
            "$defs": {
                "Circle": { "type": "object" },
                "Square": { "type": "object" }
            }
        }),
    );
    let spec = build_spec(&config, &[]);

    let any_of = &spec["components"]["schemas"]["Shape"]["anyOf"];
    assert_eq!(any_of[0]["$ref"], "#/components/schemas/Circle");
    assert_eq!(any_of[1]["$ref"], "#/components/schemas/Square");
}

#[test]
fn route_schema_takes_precedence_over_registry() {
    let config = OpenApiConfig::new("Test", "1.0.0").with_raw_schema(
        "User",
        json!({"type": "string", "description": "from registry"}),
    );

    let routes = vec![{
        let mut r = route("POST", "/users", "create_user");
        r.request_body = Some(json_body("User", json!({"type": "object", "description": "from route"})));
        r
    }];
    let spec = build_spec(&config, &routes);
    // Route schema wins
    assert_eq!(
        spec["components"]["schemas"]["User"]["description"],
        "from route"
    );
}

#[test]
fn schema_override_replaces_route_schema() {
    let config = OpenApiConfig::new("Test", "1.0.0").with_schema_override(
        "User",
        json!({"type": "object", "description": "overridden"}),
    );

    let routes = vec![{
        let mut r = route("POST", "/users", "create_user");
        r.request_body = Some(json_body("User", json!({"type": "object", "description": "from route"})));
        r
    }];
    let spec = build_spec(&config, &routes);
    // Override wins over route
    assert_eq!(
        spec["components"]["schemas"]["User"]["description"],
        "overridden"
    );
}

#[test]
fn schema_override_replaces_error_schema() {
    let config = OpenApiConfig::new("Test", "1.0.0").with_schema_override(
        "ErrorResponse",
        json!({
            "type": "object",
            "properties": {
                "code": { "type": "integer" },
                "message": { "type": "string" }
            }
        }),
    );
    let routes = vec![RouteInfo {
        rejection_kinds: vec![RejectionKind::Internal],
        ..route("GET", "/test", "test")
    }];
    let spec = build_spec(&config, &routes);
    // Override replaces the envelope's own ErrorResponse component
    assert!(spec["components"]["schemas"]["ErrorResponse"]["properties"]["code"].is_object());
    assert_eq!(
        spec["paths"]["/test"]["get"]["responses"]["500"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ErrorResponse"
    );
}

#[derive(schemars::JsonSchema)]
#[allow(dead_code)]
struct Event {
    kind: String,
    payload: serde_json::Value,
}

#[test]
fn with_schema_generic_method() {
    let config = OpenApiConfig::new("Test", "1.0.0").with_schema::<Event>();
    let spec = build_spec(&config, &[]);
    let event = &spec["components"]["schemas"]["Event"];
    assert_eq!(event["type"], "object");
    assert!(event["properties"]["kind"].is_object());
}

#[test]
fn with_schema_registry_merges_all() {
    let mut registry = r2e_openapi::SchemaRegistry::new();
    registry.register("Alpha", json!({"type": "string"}));
    registry.register("Beta", json!({"type": "integer"}));

    let config = OpenApiConfig::new("Test", "1.0.0").with_schema_registry(registry);
    let spec = build_spec(&config, &[]);
    assert_eq!(spec["components"]["schemas"]["Alpha"]["type"], "string");
    assert_eq!(spec["components"]["schemas"]["Beta"]["type"], "integer");
}

#[test]
fn empty_registry_does_not_affect_spec() {
    let spec_without = build_spec(&default_config(), &[]);
    let config_with = OpenApiConfig::new("Test API", "0.1.0");
    let spec_with = build_spec(&config_with, &[]);
    // Both specs should have the same structure
    assert_eq!(
        spec_without["components"]["schemas"],
        spec_with["components"]["schemas"]
    );
}

// ── Multipart request bodies ─────────────────────────────────────────────────

fn multipart_form_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "avatar": { "type": "string", "format": "binary" }
        },
        "required": ["name", "avatar"]
    })
}

#[test]
fn typed_multipart_request_body_uses_form_data_content_type() {
    let routes = vec![RouteInfo {
        request_body: Some(body(
            "multipart/form-data",
            Some(("ProfileUpload".to_string(), multipart_form_schema())),
        )),
        ..route("POST", "/uploads", "upload_profile")
    }];
    let spec = build_spec(&default_config(), &routes);

    let req_body = &spec["paths"]["/uploads"]["post"]["requestBody"];
    assert_eq!(req_body["required"], true);
    assert!(
        req_body["content"].get("application/json").is_none(),
        "multipart body must not be modeled as JSON"
    );
    assert_eq!(
        req_body["content"]["multipart/form-data"]["schema"]["$ref"],
        "#/components/schemas/ProfileUpload"
    );
}

#[test]
fn typed_multipart_schema_lands_in_components() {
    let routes = vec![RouteInfo {
        request_body: Some(body(
            "multipart/form-data",
            Some(("ProfileUpload".to_string(), multipart_form_schema())),
        )),
        ..route("POST", "/uploads", "upload_profile")
    }];
    let spec = build_spec(&default_config(), &routes);

    let schema = &spec["components"]["schemas"]["ProfileUpload"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["avatar"]["format"], "binary");
    assert_eq!(schema["required"], json!(["name", "avatar"]));
}

#[test]
fn raw_multipart_request_body_is_free_form() {
    // Raw `Multipart` extractor: a content type but no named body type.
    let routes = vec![RouteInfo {
        request_body: Some(body("multipart/form-data", None)),
        ..route("POST", "/uploads/raw", "upload_raw")
    }];
    let spec = build_spec(&default_config(), &routes);

    let req_body = &spec["paths"]["/uploads/raw"]["post"]["requestBody"];
    assert_eq!(req_body["required"], true);
    assert_eq!(
        req_body["content"]["multipart/form-data"]["schema"],
        json!({ "type": "object" })
    );
}

#[test]
fn multipart_request_body_documents_its_rejections() {
    // The macro infers a multipart body's kinds; the builder documents each
    // one at the envelope's status (default: 415 / 413 / 400).
    let routes = vec![RouteInfo {
        request_body: Some(body("multipart/form-data", None)),
        rejection_kinds: vec![
            RejectionKind::UnsupportedMediaType,
            RejectionKind::PayloadTooLarge,
            RejectionKind::MalformedBody,
        ],
        ..route("POST", "/uploads/raw", "upload_raw")
    }];
    let spec = build_spec(&default_config(), &routes);

    let responses = &spec["paths"]["/uploads/raw"]["post"]["responses"];
    for status in ["400", "413", "415"] {
        assert!(
            responses[status].is_object(),
            "a multipart body can fail with {status}, so it must be documented"
        );
    }
}

#[test]
fn json_request_body_uses_application_json() {
    let routes = vec![RouteInfo {
        request_body: Some(json_body("CreateUser", json!({"type": "object"}))),
        ..route("POST", "/users", "create_user")
    }];
    let spec = build_spec(&default_config(), &routes);

    assert!(
        spec["paths"]["/users"]["post"]["requestBody"]["content"]["application/json"].is_object()
    );
}
