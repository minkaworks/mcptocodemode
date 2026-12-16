//! Port of demo.test.ts: the offline mail comparison.

use mcptocodemode::demo::{measure_mail, run_demo};
use serde_json::{Value, json};

#[tokio::test]
async fn checks_equal_answers_and_upstream_work_without_exposing_the_attachment_or_body() {
    let result = measure_mail().await.unwrap();
    assert_eq!(result["correct"], true);
    assert_eq!(result["plain"]["correct"], true);
    assert_eq!(result["answer"], json!({ "unread": 10, "thread": "t21", "indexed": { "bytes": 150000, "mimeType": "image/png" } }));
    assert_eq!(result["plain"]["answer"], result["answer"]);
    let tools: Vec<&str> = result["plain"]["calls"].as_array().unwrap().iter().map(|c| c["tool"].as_str().unwrap()).collect();
    assert_eq!(tools, ["search_threads", "search_threads", "search_threads", "get_message", "get_attachment", "index_attachment"]);
    assert_eq!(result["codeMode"]["upstreamCalls"].as_u64().unwrap() as usize, tools.len());
    assert_eq!(result["codeMode"]["containsBase64"], false);
    assert_eq!(result["codeMode"]["containsBody"], false);
    assert!(result["codeMode"]["envelopeBytes"].as_u64() < result["plain"]["resultBytes"].as_u64());
    // The same sizes as the TypeScript release measured.
    assert_eq!(result["plain"]["resultBytes"], 230_668);
}

#[tokio::test]
async fn labels_its_measurement_limits_and_offers_parseable_json() {
    assert!(run_demo(false).await.unwrap().contains("Discovery and input bytes are excluded"));
    let parsed: Value = serde_json::from_str(&run_demo(true).await.unwrap()).unwrap();
    assert_eq!(parsed["correct"], true);
    assert_eq!(parsed["plain"]["correct"], true);
}
