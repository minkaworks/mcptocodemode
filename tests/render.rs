//! Ports of schema.test.ts, search.test.ts, describe.test.ts, ident.test.ts,
//! and the pure parts of protocol.test.ts, plus byte-for-byte checks against
//! what the TypeScript release rendered (tests/golden/render.json).

mod common;

use mcptocodemode::cache::spec_key;
use mcptocodemode::catalog::{catalog_from_flat_tools, catalog_from_servers, namespace_from_tools};
use mcptocodemode::config::{ServerSpec, Transport};
use mcptocodemode::describe::{describe_target, render_sdk};
use mcptocodemode::ident::{to_ident, unique_ident, unique_method_ident};
use mcptocodemode::schema::{RenderOpts, input_type, schema_to_type};
use mcptocodemode::search::{SearchOptions, search_catalog};
use mcptocodemode::types::{Catalog, ListedTool};
use serde_json::{Value, json};
use std::collections::HashSet;

fn golden() -> Value {
    serde_json::from_str(include_str!("golden/render.json")).unwrap()
}

fn render(schema: Value) -> String {
    schema_to_type(Some(&schema), 0, RenderOpts::default())
}

fn search(catalog: &Catalog, query: &str, limit: Option<i64>) -> Value {
    Value::Object(search_catalog(catalog, query, SearchOptions { server: None, limit }).unwrap())
}

fn calendar() -> Catalog {
    let cal = common::tools(json!([
        { "name": "list-events", "description": "List events.", "inputSchema": { "type": "object", "required": ["calendarId"], "properties": { "calendarId": { "type": "string" } } } },
        { "name": "delete", "description": "A reserved word.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "read", "inputSchema": { "type": "object", "properties": {} }, "outputSchema": { "type": "object", "required": ["content"], "properties": { "content": { "type": "string" } } } },
        { "name": "multi", "description": "Line one.\nLine two with */ end.", "inputSchema": { "type": "object", "properties": {
            "a-b": { "type": ["string", "null"] },
            "t": { "type": "array", "items": [{ "type": "string" }, { "type": "number" }] },
            "e": { "enum": ["x", 1, null, {}] },
            "c": { "const": true },
            "m": { "type": "object", "additionalProperties": { "type": "integer" } },
            "o": { "type": "object", "additionalProperties": true },
            "z": { "type": "object", "additionalProperties": false }
        } } }
    ]));
    let notes = common::tools(json!([{ "name": "get", "inputSchema": { "type": "object", "properties": {} } }]));
    catalog_from_servers(&[("google-calendar", cal), ("notes", notes), ("state", vec![])])
}

fn flat() -> Catalog {
    catalog_from_flat_tools(&common::tools(json!([
        { "name": "gmail__search", "description": "Search for relevant emails in the user's connected Gmail account.", "inputSchema": { "type": "object", "required": ["query"], "properties": { "query": { "type": "string", "description": "Gmail search query" } } } },
        { "name": "gmail__list_labels", "description": "List all Gmail labels.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "google_calendar__search", "description": "Search for events in Google Calendar.", "inputSchema": { "type": "object", "properties": { "time_min": { "type": "string" }, "time_max": { "type": "string" } } } },
        { "name": "cursor__user-Trello-trelloReadCard", "description": "Read a Trello card.", "inputSchema": { "type": "object", "required": ["cardId"], "properties": { "cardId": { "type": "string" } } } },
        { "name": "gmail__get_Label", "description": "x", "inputSchema": {} },
        { "name": "gmail__getLabel", "description": "x", "inputSchema": {} },
        { "name": "gmail__get-label", "description": "x", "inputSchema": {} },
        { "name": "gmail__GetLabel", "description": "x", "inputSchema": {} }
    ])))
    .unwrap()
}

#[test]
fn renders_what_the_typescript_release_rendered() {
    let golden = golden();
    let cal = calendar();
    assert_eq!(render_sdk(&cal), golden["sdk"].as_str().unwrap());
    assert_eq!(describe_target(&cal, "google_calendar.multi").unwrap(), golden["describeMulti"].as_str().unwrap());
    assert_eq!(describe_target(&cal, "state_").unwrap(), golden["describeState"].as_str().unwrap());
    let flat = flat();
    assert_eq!(search(&flat, "unread email", None), golden["flatSearch"]);
    assert_eq!(search(&flat, "label", None), golden["flatSearchLabel"]);
    assert_eq!(search(&flat, "", Some(25)), golden["flatEmpty"]);
    let big_tools: Vec<ListedTool> = (0..200)
        .map(|i| {
            ListedTool::from_value(&json!({
                "name": format!("tool_{i}"),
                "description": "d".repeat(150),
                "inputSchema": { "type": "object", "properties": { "a": { "type": "string", "description": "p".repeat(300) } } }
            }))
            .unwrap()
        })
        .collect();
    let big = catalog_from_servers(&[("big", big_tools)]);
    assert_eq!(describe_target(&big, "big").unwrap(), golden["bigServer"].as_str().unwrap());
    assert_eq!(search(&big, "tool 5", Some(3)), golden["bigSearch"]);
}

#[test]
fn keys_specs_as_the_typescript_release_did() {
    let golden = golden();
    let mut http = ServerSpec::remote("docs", Transport::Http, "https://example.com/mcp");
    http.headers = Some(
        [("Authorization", "Bearer s3cret"), ("x-API_key", "1"), ("X_b", "2"), ("x-a", "3")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    );
    assert_eq!(spec_key(&http), golden["keys"]["http"].as_str().unwrap());
    let mut stdio = ServerSpec::stdio("tiny", "node", &["a", "b"]);
    stdio.env = Some(
        [("B_X", "1"), ("BX", "2"), ("a", "3"), ("A", "4"), ("a-b", "5")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    );
    stdio.cwd = Some("/tmp".into());
    assert_eq!(spec_key(&stdio), golden["keys"]["stdio"].as_str().unwrap());
}

// schema.test.ts
#[test]
fn renders_objects_enums_unions_and_arrays() {
    let ty = render(json!({
        "type": "object",
        "required": ["action", "to"],
        "properties": {
            "action": { "type": "string", "enum": ["create_event", "link"], "description": "What to do" },
            "to": { "type": "array", "items": { "type": "string" }, "description": "Recipients" },
            "extra": { "oneOf": [{ "type": "string" }, { "type": "array", "items": { "type": "string" } }] },
            "content-type": { "type": "string" }
        }
    }));
    assert!(ty.contains("action: \"create_event\" | \"link\";"));
    assert!(ty.contains("to: string[];"));
    assert!(ty.contains("extra?: string | string[];"));
    assert!(ty.contains("\"content-type\"?: string;"));
    assert!(ty.contains("/** What to do */"));
}

#[test]
fn renders_an_empty_closed_object_as_braces() {
    assert_eq!(render(json!({ "type": "object", "properties": {}, "additionalProperties": false })), "{}");
}

#[test]
fn parenthesizes_an_array_of_a_union() {
    assert_eq!(
        render(json!({ "type": "array", "items": { "anyOf": [{ "type": "string" }, { "type": "number" }] } })),
        "(string | number)[]"
    );
    assert_eq!(render(json!({ "type": "array", "items": { "type": "string" } })), "string[]");
}

#[test]
fn keeps_properties_when_a_union_only_states_requirements() {
    for key in ["anyOf", "oneOf"] {
        let ty = render(json!({
            "type": "object",
            "properties": { "url": { "type": "string" }, "path": { "type": "string" } },
            key: [{ "required": ["url"] }, { "required": ["path"] }]
        }));
        assert!(ty.contains("url?: string;"), "{key}: {ty}");
        assert!(ty.contains("path?: string;"), "{key}: {ty}");
    }
}

#[test]
fn still_renders_unions_of_real_types() {
    assert_eq!(render(json!({ "anyOf": [{ "type": "string" }, { "type": "number" }] })), "string | number");
    assert_eq!(render(json!({ "oneOf": [{ "type": "string" }, { "type": "null" }] })), "string | null");
}

// Servers written with nested models, e.g. Pydantic, send a local $ref
// instead of the schema itself.
#[test]
fn renders_local_refs_as_if_written_in_place() {
    let filter = json!({
        "type": "object",
        "properties": { "status": { "enum": ["open", "closed"] }, "limit": { "type": "integer" } },
        "required": ["status"]
    });
    // A property that is a local $ref, under #/$defs and the older #/definitions.
    for defs in ["$defs", "definitions"] {
        let ty = render(json!({
            "type": "object",
            "properties": { "filter": { "$ref": format!("#/{defs}/Filter") } },
            "required": ["filter"],
            defs: { "Filter": filter.clone() }
        }));
        let in_place = render(json!({ "type": "object", "properties": { "filter": filter.clone() }, "required": ["filter"] }));
        assert_eq!(ty, in_place, "{defs}: {ty}");
    }
    // The same reference inside an array and inside anyOf.
    assert_eq!(
        render(json!({
            "type": "object",
            "properties": { "filters": { "type": "array", "items": { "$ref": "#/$defs/Filter" } } },
            "$defs": { "Filter": filter.clone() }
        })),
        render(json!({ "type": "object", "properties": { "filters": { "type": "array", "items": filter.clone() } } }))
    );
    assert_eq!(
        render(json!({ "anyOf": [{ "$ref": "#/$defs/Filter" }, { "type": "string" }], "$defs": { "Filter": filter } })),
        render(json!({ "anyOf": [filter, { "type": "string" }] }))
    );
    // A schema that refers to itself must not loop forever. `unknown` is fine
    // at the point where it repeats.
    let ty = render(json!({
        "$ref": "#/$defs/Node",
        "$defs": { "Node": {
            "type": "object",
            "properties": { "value": { "type": "string" }, "next": { "$ref": "#/$defs/Node" } },
            "required": ["value"]
        } }
    }));
    assert!(ty.contains("value: string;"), "{ty}");
    assert!(ty.contains("next?:"), "{ty}");
    // A reference that does not resolve stays `unknown`; only local
    // #/$defs and #/definitions references resolve.
    let ty = render(json!({ "type": "object", "properties": { "x": { "$ref": "#/$defs/Missing" } } }));
    assert!(ty.contains("x?: unknown;"), "{ty}");
    assert_eq!(render(json!({ "$ref": "https://example.com/Filter" })), "unknown");
}

// Types that all refer to each other would render every possible path
// through them; a fourth open reference stops at `unknown`.
#[test]
fn stops_following_refs_beyond_three_open() {
    let mut defs = serde_json::Map::new();
    for i in 0..8 {
        let mut properties = serde_json::Map::new();
        for j in 0..8 {
            properties.insert(format!("p{j}"), json!({ "$ref": format!("#/$defs/T{j}") }));
        }
        defs.insert(format!("T{i}"), json!({ "type": "object", "properties": properties }));
    }
    let ty = render(json!({ "$ref": "#/$defs/T0", "$defs": defs }));
    assert!(ty.contains("p0?:"), "{ty}");
    assert!(ty.len() < 50 * 1024, "renders {} bytes", ty.len());
}

// `~1` and `~0` stand for `/` and `~` in a pointer segment.
#[test]
fn unescapes_json_pointer_segments() {
    let inner = json!({ "type": "object", "properties": { "ok": { "type": "boolean" } }, "required": ["ok"] });
    let in_place = render(json!({ "type": "object", "properties": { "x": inner.clone() }, "required": ["x"] }));
    // A definition named `a/b` is referenced as `#/$defs/a~1b`.
    let ty = render(json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/a~1b" } },
        "required": ["x"],
        "$defs": { "a/b": inner.clone() }
    }));
    assert_eq!(ty, in_place, "{ty}");
    // `~0` stands for `~`, and `~1` is replaced first, so `#/$defs/a~01b`
    // names the definition `a~1b` rather than `a/b`.
    let ty = render(json!({
        "type": "object",
        "properties": { "x": { "$ref": "#/$defs/a~01b" } },
        "required": ["x"],
        "$defs": { "a~1b": inner }
    }));
    assert_eq!(ty, in_place, "{ty}");
}

// search.test.ts
fn search_catalog_fixture() -> Catalog {
    catalog_from_flat_tools(&common::tools(json!([
        { "name": "gmail__search", "description": "Search for relevant emails in the user's connected Gmail account.", "inputSchema": { "type": "object", "required": ["query"], "properties": { "query": { "type": "string", "description": "Gmail search query" } } } },
        { "name": "gmail__list_labels", "description": "List all Gmail labels.", "inputSchema": { "type": "object", "properties": {} } },
        { "name": "google_calendar__search", "description": "Search for events in Google Calendar.", "inputSchema": { "type": "object", "properties": { "time_min": { "type": "string" }, "time_max": { "type": "string" } } } },
        { "name": "cursor__user-Trello-trelloReadCard", "description": "Read a Trello card.", "inputSchema": { "type": "object", "required": ["cardId"], "properties": { "cardId": { "type": "string" } } } }
    ])))
    .unwrap()
}

#[test]
fn keeps_the_full_catalog_out_of_a_search_hit() {
    let found = search(&search_catalog_fixture(), "unread email", None);
    let idents: Vec<&str> = found["servers"].as_array().unwrap().iter().map(|s| s["ident"].as_str().unwrap()).collect();
    assert_eq!(idents, ["gmail", "google_calendar", "cursor"]);
    assert_eq!(found["hits"][0]["method"], "search");
    assert_eq!(found["hits"][0]["server"], "gmail");
    assert_eq!(found["hits"][0]["required"], json!(["query"]));
    assert!(!found["hits"][0].to_string().contains("inputSchema"));
}

#[test]
fn describes_one_method_as_typescript() {
    let ts = describe_target(&search_catalog_fixture(), "gmail.search").unwrap();
    assert!(ts.contains("gmail.search(input:"));
    assert!(ts.contains("query: string"));
    assert!(ts.contains("Promise<unknown>"));
    let cursor = describe_target(&search_catalog_fixture(), "cursor.user_Trello_trelloReadCard").unwrap();
    assert!(cursor.contains("cardId: string"));
}

#[test]
fn inlines_the_signature_of_the_top_matches_but_not_of_an_empty_sample() {
    let catalog = catalog_from_servers(&[(
        "notes",
        common::tools(json!([
            { "name": "get", "description": "Read one note.", "inputSchema": { "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } } },
            { "name": "list", "description": "List notes.", "inputSchema": { "type": "object", "properties": {} } }
        ])),
    )]);
    let found = search(&catalog, "get one note", None);
    let signature = found["hits"][0]["signature"].as_str().unwrap();
    assert!(signature.contains("notes.get(input: {"));
    assert!(signature.contains("id: string;"));
    let sample = search(&catalog, "", None);
    assert!(sample["hits"].as_array().unwrap().iter().all(|h| h.get("signature").is_none()));
}

#[test]
fn describes_a_tool_that_lists_alternative_requirements() {
    let catalog = catalog_from_servers(&[(
        "fetch",
        common::tools(json!([{
            "name": "fetch",
            "description": "Fetch by url or by path.",
            "inputSchema": {
                "type": "object",
                "properties": { "url": { "type": "string" }, "path": { "type": "string" } },
                "anyOf": [{ "required": ["url"] }, { "required": ["path"] }]
            }
        }])),
    )]);
    let ts = describe_target(&catalog, "fetch.fetch").unwrap();
    assert!(ts.contains("url?: string;"), "{ts}");
    assert!(ts.contains("path?: string;"), "{ts}");
}

// describe.test.ts. The TypeScript suite ran tsc over the SDK; here the SDK
// has to equal the TypeScript release's output byte for byte (above).
#[test]
fn describe_renders_the_sdk_and_dotted_methods() {
    let cal = calendar();
    let sdk = render_sdk(&cal);
    assert!(sdk.contains("declare const google_calendar: {"));
    assert!(sdk.contains("list_events(input: {"));
    assert!(sdk.contains("resources: {"));
    assert!(sdk.contains("delete(input?:"));
    let read = describe_target(&cal, "google_calendar.read").unwrap();
    let compact: String = read.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(compact.contains("Promise<{ content: string; }>"), "{read}");
    assert!(describe_target(&cal, "google_calendar.delete").unwrap().contains("Promise<unknown>"));
    assert!(describe_target(&cal, "notes.resources.read").unwrap().contains("uri: string;"));
    assert!(describe_target(&cal, "google_calendar.list_events").unwrap().contains("google_calendar.list_events(input: {"));
    assert!(describe_target(&cal, "notes.prompts.get").unwrap().contains("notes.prompts.get(input: {"));
}

#[test]
fn describes_local_refs_in_input_and_output_schemas() {
    let catalog = catalog_from_servers(&[(
        "issues",
        common::tools(json!([
            {
                "name": "find",
                "description": "Find issues.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "filter": { "$ref": "#/$defs/Filter" } },
                    "required": ["filter"],
                    "$defs": { "Filter": {
                        "type": "object",
                        "properties": { "status": { "enum": ["open", "closed"] }, "limit": { "type": "integer" } },
                        "required": ["status"]
                    } }
                }
            },
            {
                "name": "read",
                "description": "Read one issue.",
                "inputSchema": { "type": "object", "properties": {} },
                "outputSchema": {
                    "type": "object",
                    "properties": { "issue": { "$ref": "#/$defs/Issue" } },
                    "required": ["issue"],
                    "$defs": { "Issue": { "type": "object", "properties": { "title": { "type": "string" } }, "required": ["title"] } }
                }
            }
        ])),
    )]);
    // The issue's example: the fields of Filter, as if written in place.
    let find = describe_target(&catalog, "issues.find").unwrap();
    let compact: String = find.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(compact.contains("find(input: { filter: { status: \"open\" | \"closed\"; limit?: number; }; }): Promise<unknown>;"), "{find}");
    // A $ref in an outputSchema shows in the Promise type.
    let read = describe_target(&catalog, "issues.read").unwrap();
    let compact: String = read.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(compact.contains("Promise<{ issue: { title: string; }; }>;"), "{read}");
    // A search hit inlines the same signature.
    let found = search(&catalog, "find issues", None);
    let signature = found["hits"][0]["signature"].as_str().unwrap();
    assert!(signature.contains("status: \"open\" | \"closed\";"), "{signature}");
}

// Pydantic v1 writes an allOf with one $ref for a nested model that has a
// description or a default.
#[test]
fn describes_the_fields_of_an_all_of_parameter() {
    let catalog = catalog_from_servers(&[(
        "orders",
        common::tools(json!([{
            "name": "find",
            "description": "Find orders.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": { "description": "Which orders to return", "allOf": [{ "$ref": "#/definitions/Filter" }] },
                    "exclude": { "default": { "status": "closed" }, "allOf": [{ "$ref": "#/definitions/Filter" }] }
                },
                "definitions": { "Filter": {
                    "type": "object",
                    "properties": { "status": { "enum": ["open", "closed"] }, "limit": { "type": "integer" } },
                    "required": ["status"]
                } }
            }
        }])),
    )]);
    let found = search(&catalog, "find orders", None);
    for (from, ts) in [
        ("describe", describe_target(&catalog, "orders.find").unwrap()),
        ("search", found["hits"][0]["signature"].as_str().unwrap().to_string()),
        ("sdk", render_sdk(&catalog)),
    ] {
        let compact: String = ts.split_whitespace().collect::<Vec<_>>().join(" ");
        for key in ["filter", "exclude"] {
            let expected = format!("{key}?: {{ status: \"open\" | \"closed\"; limit?: number; }};");
            assert!(compact.contains(&expected), "{from}, {key}: {ts}");
        }
    }
}

// An intersection and one merged object both require every part.
#[test]
fn requires_every_part_of_an_all_of() {
    let ty = render(json!({ "allOf": [
        { "type": "object", "properties": { "a": { "type": "string" } }, "required": ["a"] },
        { "type": "object", "properties": { "b": { "type": "number" } }, "required": ["b"] }
    ] }));
    let compact: String = ty.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(["{ a: string; } & { b: number; }", "{ a: string; b: number; }"].contains(&compact.as_str()), "{ty}");
    // An array of both parts, not the first part and an array of the second.
    let parts = json!([{ "type": "string" }, { "enum": ["x"] }]);
    assert_eq!(render(json!({ "type": "array", "items": { "allOf": parts } })), "(string & \"x\")[]");
    // Properties next to the allOf apply too, and a part that only states
    // requirements makes them required.
    let ty = render(json!({
        "type": "object",
        "properties": { "a": { "type": "string" } },
        "allOf": [{ "type": "object", "properties": { "b": { "type": "number" } } }, { "required": ["a"] }]
    }));
    let compact: String = ty.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(compact, "{ a: string; } & { b?: number; }", "{ty}");
    // So does a `required` in one part that names a property of another, here
    // through a $ref, a union and a nested allOf. A nested field keeps its own.
    let ty = render(json!({
        "allOf": [
            { "$ref": "#/$defs/A" },
            { "anyOf": [{ "properties": { "b": { "type": "number" } } }, { "type": "null" }] },
            { "allOf": [{ "properties": { "c": { "type": "string" } } }] },
            { "properties": { "d": { "type": "string" } }, "required": ["a", "b", "c"] }
        ],
        "$defs": { "A": { "properties": { "a": { "properties": { "a": { "type": "string" } } } } } }
    }));
    let compact: String = ty.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(compact, "{ a: { a?: string; }; } & ({ b: number; } | null) & { c: string; } & { d?: string; }", "{ty}");
    // With no part that renders, `unknown` is fine.
    assert_eq!(render(json!({ "allOf": [{ "$ref": "#/$defs/Missing" }, {}] })), "unknown");
}

#[test]
fn leaves_a_bare_object_out_of_an_all_of() {
    let part = json!({ "type": "object", "properties": { "a": { "type": "string" } } });
    assert_eq!(render(json!({ "type": "object", "allOf": [part] })), render(part));
    // It stays when no other part renders.
    for parts in [json!([]), json!([{}]), json!([{ "type": "object" }])] {
        assert_eq!(render(json!({ "type": "object", "allOf": parts })), "Record<string, unknown>");
    }
}

#[test]
fn requires_the_input_when_a_part_of_its_all_of_requires_a_field() {
    let input = |required: Value| {
        let filter = json!({ "properties": { "a": { "type": "string" } }, "required": required, "allOf": [{ "$ref": "#/$defs/Filter" }] });
        json!({ "type": "object", "allOf": [{ "$ref": "#/$defs/Filter" }], "$defs": { "Filter": filter } })
    };
    // Filter refers to itself, which must not loop.
    let (ty, optional) = input_type(&input(json!(["a"])), RenderOpts::default());
    assert!(ty.contains("a: string;"), "{ty}");
    assert!(!optional);
    assert!(input_type(&input(json!([])), RenderOpts::default()).1);
    let inline = json!({ "allOf": [{ "properties": { "a": { "type": "string" } } }, { "required": ["a"] }] });
    assert!(!input_type(&inline, RenderOpts::default()).1);
}

// `A | B & C` is A, or B and C. A union part needs parentheses, unless the
// other part is repeated in each alternative.
#[test]
fn keeps_the_meaning_of_a_union_inside_an_all_of() {
    for key in ["anyOf", "oneOf"] {
        let union = json!({ key: [
            { "type": "object", "properties": { "a": { "type": "string" } }, "required": ["a"] },
            { "type": "object", "properties": { "b": { "type": "string" } }, "required": ["b"] }
        ] });
        let other = json!({ "type": "object", "properties": { "c": { "type": "string" } }, "required": ["c"] });
        let ty = render(json!({ "allOf": [union, other] }));
        let compact: String = ty.split_whitespace().collect::<Vec<_>>().join(" ");
        let (a, b, c) = ("{ a: string; }", "{ b: string; }", "{ c: string; }");
        let same_meaning = [
            format!("({a} | {b}) & {c}"),
            format!("{a} & {c} | {b} & {c}"),
            format!("({a} & {c}) | ({b} & {c})"),
            "{ a: string; c: string; } | { b: string; c: string; }".to_string(),
        ];
        assert!(same_meaning.contains(&compact), "{key}: {ty}");
    }
}

// ident.test.ts
#[test]
fn sanitizes_identifiers_and_suffixes_collisions() {
    assert_eq!(to_ident("user-Trello-trelloWritePlanner___11"), "user_Trello_trelloWritePlanner_11");
    assert_eq!(to_ident("123abc"), "_123abc");
    assert_eq!(to_ident("return"), "return_");
    let mut used = HashSet::new();
    assert_eq!(unique_ident("search", &mut used), "search");
    assert_eq!(unique_ident("search", &mut used), "search_2");
    let mut used: HashSet<String> = ["resources".to_string(), "prompts".to_string()].into();
    assert_eq!(unique_method_ident("delete", &mut used), "delete");
    assert_eq!(unique_method_ident("new", &mut used), "new");
    assert_eq!(unique_method_ident("constructor", &mut used), "constructor_");
    assert_eq!(unique_method_ident("resources", &mut used), "resources_2");
}

// protocol.test.ts, the pure parts.
#[test]
fn reserves_resources_and_prompts_and_describes_a_dotted_method() {
    let server = namespace_from_tools(
        "box",
        &common::tools(
            json!([{ "name": "resources", "description": "Not the protocol object.", "inputSchema": { "type": "object", "properties": {} } }]),
        ),
        &mut HashSet::new(),
    );
    assert_eq!(server.tools.iter().find(|t| t.name == "resources").unwrap().method, "resources_2");
    let ts = describe_target(&Catalog { servers: vec![server] }, "box.resources.read").unwrap();
    assert!(ts.contains("box.resources.read(input:"));
    assert!(ts.contains("uri: string"));
}

#[test]
fn keeps_protocol_methods_out_of_an_empty_search_and_finds_them_by_name() {
    let catalog = catalog_from_servers(&[(
        "notes",
        common::tools(json!([{ "name": "list", "description": "List notes.", "inputSchema": { "type": "object", "properties": {} } }])),
    )]);
    let sample = search(&catalog, "", None);
    assert_eq!(sample["servers"][0], json!({ "name": "notes", "ident": "notes", "toolCount": 1 }));
    let methods: Vec<&str> = sample["hits"].as_array().unwrap().iter().map(|h| h["method"].as_str().unwrap()).collect();
    assert_eq!(methods, ["list"]);
    let found = search(&catalog, "resources", None);
    assert!(found["hits"].as_array().unwrap().iter().any(|h| h["method"] == "resources.list"));
}
