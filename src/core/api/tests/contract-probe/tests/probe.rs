//! The probe served through the generated registration. Every expectation
//! here is written by hand: none reads the generated table or bundle.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

async fn get(uri: &str) -> (StatusCode, String) {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = canaveral_contract_probe::router()
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 16).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn the_probe_answers_with_its_limit() {
    assert_eq!(
        get("/contract-probe?limit=3").await,
        (StatusCode::OK, r#"{"limit":3}"#.to_owned())
    );
}

#[tokio::test]
async fn a_limit_below_the_minimum_is_an_invalid_request() {
    let (status, body) = get("/contract-probe?limit=0").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let problem: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["code"], "invalid_request");
    assert_eq!(problem["status"], 400);
    assert_eq!(problem["field"], "/limit");
}

#[tokio::test]
async fn an_unknown_path_is_not_found() {
    let (status, _) = get("/contract-probe/unknown").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
