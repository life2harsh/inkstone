mod common;

use common::*;
use inkstone_core::protocol::{OwnerSetupRequest, PasskeyCeremony};
use reqwest::header::{COOKIE, SET_COOKIE};
use serde_json::{Value, json};
use uuid::Uuid;

const PASSWORD: &str = "correct horse battery staple";
const EMAIL: &str = "owner@example.com";

#[tokio::test]
async fn passkeys_need_a_session_and_password_and_challenges_are_single_use() {
    let (base, pool) = setup_production().await;
    sqlx::query("DELETE FROM passkey_challenges")
        .execute(&pool)
        .await
        .unwrap();
    let http = client();
    let token = issue_owner_setup(&pool, EMAIL).await;
    let signed_up = http
        .post(format!("{base}/api/auth/owner-setup"))
        .json(&OwnerSetupRequest {
            token,
            email: Some(EMAIL.into()),
            password: PASSWORD.into(),
            device_id: Uuid::new_v4(),
            device_name: None,
        })
        .send()
        .await
        .unwrap();
    let cookie = signed_up.headers()[SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let post = async |path: &str, cookie: &str, body: Value| {
        let response = http
            .post(format!("{base}/api/auth/passkeys{path}"))
            .header(COOKIE, cookie)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        (status, response.json::<Value>().await.unwrap_or_default())
    };
    let right = json!({ "password": PASSWORD });
    let wrong = json!({ "password": "not the right password" });

    assert_eq!(post("/register/start", "", right.clone()).await.0, 401);
    assert_eq!(post("/register/start", &cookie, wrong.clone()).await.0, 403);
    let other = format!("/{}/remove", Uuid::new_v4());
    assert_eq!(post(&other, &cookie, wrong).await.0, 403);
    assert_eq!(post(&other, &cookie, right.clone()).await.0, 404);

    let (status, started) = post("/register/start", &cookie, right).await;
    assert_eq!(status, 200);
    let started: PasskeyCeremony = serde_json::from_value(started).unwrap();
    let public_key = &started.options["publicKey"];
    assert_eq!(public_key["rp"]["id"], "inkstone.test");
    assert_eq!(
        public_key["authenticatorSelection"]["residentKey"],
        "required"
    );
    assert_eq!(
        public_key["authenticatorSelection"]["userVerification"],
        "required"
    );

    let login = async || {
        let (status, body) = post("/login/start", "", json!({})).await;
        assert_eq!(status, 200);
        assert_eq!(body["options"]["publicKey"]["userVerification"], "required");
        assert!(body["options"]["mediation"].is_null());
        body["ceremony_id"].clone()
    };
    let finish = async |ceremony_id: &Value| {
        post(
            "/login/finish",
            "",
            json!({ "ceremony_id": ceremony_id, "credential": {}, "device_id": Uuid::new_v4() }),
        )
        .await
        .1["error"]
            .to_string()
    };
    let used = login().await;
    assert!(finish(&used).await.contains("couldn't be verified"));
    assert!(finish(&used).await.contains("took too long"));
    let expired = login().await;
    sqlx::query("UPDATE passkey_challenges SET expires_at = NOW()")
        .execute(&pool)
        .await
        .unwrap();
    assert!(finish(&expired).await.contains("took too long"));
    assert!(
        finish(&json!(started.ceremony_id))
            .await
            .contains("took too long")
    );

    let mut statuses = Vec::new();
    for _ in 0..21 {
        statuses.push(post("/login/start", "", json!({})).await.0);
    }
    assert_eq!(statuses.last(), Some(&429));
}
