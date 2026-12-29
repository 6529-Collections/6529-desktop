// OWNER: bridge-auth
//
// window.nativeAuth behaviour against the mock API (mock_api.rs) and the
// in-memory credential store. No real credentials, no OS store (see
// secrets.rs for the opt-in OS round trip).

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};

use super::api::ApiClient;
use super::mock_api::{Canned, MockApi};
use super::secrets::{refresh_token_account, MemoryStore, SecretStore};
use super::service::{redact_for_log, AuthError, NativeAuth};

const ADDR: &str = "0x00000000000000000000000000000000000000Aa";
const ADDR_LC: &str = "0x00000000000000000000000000000000000000aa";
const SETUP: &str = "v1.iiiiiiiiiiiiiiii.cccccccccccccccccccccccccccccccccccccccc";

struct Harness {
  api: MockApi,
  store: Arc<MemoryStore>,
  auth: NativeAuth,
  dir: PathBuf,
}

impl Drop for Harness {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.dir);
  }
}

fn harness(name: &str) -> Harness {
  let api = MockApi::start(0);
  let store = Arc::new(MemoryStore::new());
  let dir = std::env::temp_dir().join(format!("desktop-6529-auth-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  let auth = NativeAuth::new(Ok(ApiClient::new(api.base.clone())), store.clone(), &dir);
  Harness {
    api,
    store,
    auth,
    dir,
  }
}

impl Harness {
  fn account(&self, client_type: &str) -> String {
    refresh_token_account(&self.api.base, ADDR, client_type).unwrap()
  }

  fn stored(&self, client_type: &str) -> Option<String> {
    self.store.get(&self.account(client_type)).unwrap()
  }

  fn login(&self) -> Value {
    let sig = self.api.issue_nonce(ADDR);
    self
      .auth
      .session_login(&json!({
        "client_type": "desktop",
        "server_signature": sig,
        "client_signature": "0xsigned",
        "client_address": ADDR,
      }))
      .unwrap()
  }

  fn select_profile(&self) {
    self
      .auth
      .save_profiles(&json!({
        "version": 1,
        "accounts": [{ "address": ADDR, "authSessionVersion": "v2" }],
        "activeAddress": ADDR,
      }))
      .unwrap();
  }
}

fn assert_no_token_leak(api: &MockApi, value: &Value) {
  let text = value.to_string();
  let issued = api.issued_refresh_tokens();
  assert!(!issued.is_empty());
  for token in issued {
    assert!(
      !text.contains(&token),
      "refresh token reached the page: {text}"
    );
  }
}

#[test]
fn login_stores_token_and_returns_it_blank() {
  let h = harness("login");
  let response = h.login();
  assert_eq!(response["native_refresh_token"], "");
  assert_eq!(response["client_type"], "desktop");
  assert_eq!(response["address"], ADDR_LC);
  assert_eq!(response["access_token"], "access-2");
  assert!(response["access_token_expires_at"].is_string());
  assert!(response["refresh_token_expires_at"].is_string());
  assert_no_token_leak(&h.api, &response);
  // Stored natively, under the endpoint + address namespace.
  let stored = h.stored("desktop").expect("token stored");
  assert_eq!(Some(stored), h.api.session_token("desktop", ADDR));
  // The request: JSON, no Origin, no Authorization, role omitted.
  let req = h.api.last_request();
  assert_eq!(req.path, "/api/auth/session-login");
  assert_eq!(
    req.headers.get("content-type").map(String::as_str),
    Some("application/json")
  );
  assert!(!req.headers.contains_key("origin"));
  assert!(!req.headers.contains_key("authorization"));
  assert!(req.body.get("role").is_none());
  assert_eq!(req.body["client_type"], "desktop");
}

#[test]
fn login_defaults_to_desktop_and_sends_role() {
  let h = harness("login-role");
  let sig = h.api.issue_nonce(ADDR);
  let response = h
    .auth
    .session_login(&json!({
      "server_signature": sig,
      "client_signature": "0xsigned",
      "client_address": ADDR,
      "role": "0xrole",
    }))
    .unwrap();
  assert_eq!(response["client_type"], "desktop");
  assert_eq!(response["role"], "0xrole");
  assert_eq!(h.api.last_request().body["role"], "0xrole");
}

#[test]
fn invalid_requests_are_rejected_before_any_call() {
  let h = harness("invalid");
  let cases = [
    (json!(null), "Invalid native session login request"),
    (
      json!({ "server_signature": "", "client_signature": "x", "client_address": ADDR }),
      "Invalid native session login request",
    ),
    (
      json!({ "client_type": "web", "server_signature": "s", "client_signature": "x", "client_address": ADDR }),
      "Invalid native session login request",
    ),
    (
      json!({ "server_signature": "s", "client_signature": "x", "client_address": ADDR, "role": 5 }),
      "Invalid native session login request",
    ),
  ];
  for (request, message) in cases {
    assert_eq!(
      h.auth.session_login(&request).unwrap_err().message(),
      message
    );
  }
  assert_eq!(
    h.auth
      .session_refresh(&json!({ "client_address": "" }))
      .unwrap_err()
      .message(),
    "Invalid native session refresh request"
  );
  assert_eq!(
    h.auth
      .session_logout(&json!({ "client_address": ADDR }))
      .unwrap_err()
      .message(),
    "Invalid native session logout request"
  );
  assert_eq!(
    h.auth
      .remove_refresh_token(&json!({}))
      .unwrap_err()
      .message(),
    "Invalid native refresh token removal request"
  );
  assert_eq!(
    h.auth
      .create_connection_share(&json!({ "encrypted_device_setup": "private-key" }), |_| {
        panic!("invalid requests must not prompt")
      })
      .unwrap_err()
      .message(),
    "Invalid native connection share request"
  );
  assert_eq!(
    h.auth
      .create_connection_share(&json!({ "client_type": "desktop" }), |_| {
        panic!("invalid requests must not prompt")
      })
      .unwrap_err()
      .message(),
    "Invalid native connection share request"
  );
  assert_eq!(
    h.auth
      .redeem_connection_share(&json!({ "connection_share_code": "" }))
      .unwrap_err()
      .message(),
    "Invalid native connection share redeem request"
  );
  assert!(h.api.requests().is_empty());
}

#[test]
fn login_rejects_address_and_client_type_mismatch_without_storing() {
  let h = harness("mismatch");
  let base = |address: &str, client_type: &str| {
    json!({
      "address": address, "role": null, "access_token": "a", "access_token_expires_at": "t",
      "client_type": client_type, "native_refresh_token": "rt-should-not-be-stored",
      "refresh_token_expires_at": "t",
    })
  };
  let request = json!({ "server_signature": "s", "client_signature": "x", "client_address": ADDR });
  let cases = [
    (
      base("0x00000000000000000000000000000000000000bb", "desktop"),
      "Native session login response address mismatch",
    ),
    (
      base(ADDR, "native"),
      "Native session login response client type mismatch",
    ),
    (
      json!({ "address": ADDR }),
      "Invalid native session login response",
    ),
    (json!("not json"), "Invalid native session login response"),
  ];
  for (body, message) in cases {
    h.api.push_next(Canned {
      status: 201,
      body,
      headers: vec![],
    });
    assert_eq!(
      h.auth.session_login(&request).unwrap_err().message(),
      message
    );
  }
  assert!(h.store.accounts().is_empty(), "nothing stored on mismatch");
}

#[test]
fn api_errors_keep_status_message_and_retry_after() {
  let h = harness("api-error");
  let request =
    json!({ "server_signature": "unknown", "client_signature": "x", "client_address": ADDR });
  assert_eq!(
    h.auth.session_login(&request).unwrap_err(),
    AuthError::Api {
      status: 401,
      message: "Invalid signature".into(),
      retry_after: None
    }
  );
  h.api.push_next(Canned {
    status: 503,
    body: json!("<html>gateway</html>"),
    headers: vec![("Retry-After".into(), "30".into())],
  });
  assert_eq!(
    h.auth.session_login(&request).unwrap_err(),
    AuthError::Api {
      status: 503,
      message: "Service Unavailable".into(),
      retry_after: Some("30".into())
    }
  );
}

#[test]
fn refresh_rotates_the_stored_token() {
  let h = harness("refresh");
  h.login();
  let first = h.stored("desktop").unwrap();
  let request = json!({ "client_type": "desktop", "client_address": ADDR });
  let refreshed = h.auth.session_refresh(&request).unwrap();
  assert_eq!(refreshed["native_refresh_token"], "");
  assert_no_token_leak(&h.api, &refreshed);
  let req = h.api.last_request();
  assert_eq!(req.body["native_refresh_token"], first.as_str());
  assert!(!req.headers.contains_key("origin"));
  let second = h.stored("desktop").unwrap();
  assert_ne!(first, second);
  assert_eq!(Some(second.clone()), h.api.session_token("desktop", ADDR));
  // The rotated token works again; the old one is gone on the server.
  h.auth
    .session_refresh(&json!({ "client_address": ADDR_LC }))
    .unwrap();
  assert_eq!(
    h.api.last_request().body["native_refresh_token"],
    second.as_str()
  );
}

#[test]
fn refresh_without_session_or_after_rejection() {
  let h = harness("refresh-none");
  let request = json!({ "client_address": ADDR });
  assert_eq!(
    h.auth.session_refresh(&request).unwrap_err().message(),
    "Invalid session"
  );
  assert!(h.api.requests().is_empty());
  h.login();
  h.api.push_next(Canned {
    status: 429,
    body: json!({ "error": "Too many requests" }),
    headers: vec![("Retry-After".into(), "12".into())],
  });
  let err = h.auth.session_refresh(&request).unwrap_err();
  // The command layer turns API failures into NativeAuthFailure data.
  let serialized = super::serialize_result(Err(err)).unwrap();
  assert_eq!(
    serialized,
    json!({ "kind": "native-auth-api-error", "status": 429, "message": "Too many requests", "retryAfter": "12" })
  );
  // Non-API failures still reject.
  assert_eq!(
    super::serialize_result(Err(AuthError::Message("Invalid session".into()))).unwrap_err(),
    "Invalid session"
  );
  // A mismatched refresh answer keeps the old token.
  let before = h.stored("desktop").unwrap();
  h.api.push_next(Canned {
    status: 201,
    body: json!({
      "address": "0x00000000000000000000000000000000000000bb", "role": null, "access_token": "a",
      "access_token_expires_at": "t", "client_type": "desktop", "native_refresh_token": "evil",
      "refresh_token_expires_at": "t",
    }),
    headers: vec![],
  });
  assert_eq!(
    h.auth.session_refresh(&request).unwrap_err().message(),
    "Native session refresh response address mismatch"
  );
  assert_eq!(h.stored("desktop").unwrap(), before);
}

#[test]
fn logout_revokes_and_clears_storage() {
  let h = harness("logout");
  let session = h.login();
  let token = h.stored("desktop").unwrap();
  h.auth
    .session_logout(&json!({
      "access_token": session["access_token"],
      "client_type": "desktop",
      "client_address": ADDR,
      "all_sessions": true,
    }))
    .unwrap();
  let req = h.api.last_request();
  assert_eq!(req.path, "/api/auth/session-logout");
  assert_eq!(req.body["native_refresh_token"], token.as_str());
  assert_eq!(req.body["all_sessions"], true);
  assert_eq!(
    req.headers.get("authorization").map(String::as_str),
    Some("Bearer access-2")
  );
  assert!(h.stored("desktop").is_none());
  assert!(h.api.session_token("desktop", ADDR).is_none());
  // The page's follow-up removal is idempotent.
  h.auth
    .remove_refresh_token(&json!({ "client_type": "desktop", "client_address": ADDR }))
    .unwrap();
  // Logging out again: no stored session.
  assert_eq!(
    h.auth
      .session_logout(&json!({ "client_address": ADDR, "all_sessions": false }))
      .unwrap_err()
      .message(),
    "Invalid session"
  );
}

#[test]
fn failed_logout_keeps_token_for_explicit_removal() {
  let h = harness("logout-fail");
  h.login();
  h.api.push_next(Canned {
    status: 500,
    body: json!({ "error": "boom" }),
    headers: vec![],
  });
  let err = h
    .auth
    .session_logout(&json!({ "client_address": ADDR, "all_sessions": false }))
    .unwrap_err();
  assert_eq!(err.message(), "boom");
  assert!(h.stored("desktop").is_some());
  h.auth
    .remove_refresh_token(&json!({ "client_address": ADDR }))
    .unwrap();
  assert!(h.stored("desktop").is_none());
  assert!(h.store.accounts().is_empty());
}

#[test]
fn failed_logout_drops_only_the_cached_copy() {
  for unavailable in [false, true] {
    let h = harness(if unavailable {
      "logout-store"
    } else {
      "logout-api"
    });
    h.login();
    if unavailable {
      h.store.set_unavailable(true);
    } else {
      h.api.push_next(Canned {
        status: 500,
        body: json!({ "error": "offline" }),
        headers: vec![],
      });
    }
    assert!(h
      .auth
      .session_logout(&json!({ "client_address": ADDR, "all_sessions": false }))
      .is_err());
    h.store.set_unavailable(false);
    assert!(h.stored("desktop").is_some());
    // A separate client removes the session before this one retries.
    h.store.delete(&h.account("desktop")).unwrap();
    let calls = h.api.requests().len();
    let err = h
      .auth
      .session_refresh(&json!({ "client_address": ADDR }))
      .unwrap_err();
    assert_eq!(err.message(), "Invalid session");
    assert_eq!(h.api.requests().len(), calls);
  }
}

#[test]
fn connection_share_with_and_without_source_proof() {
  let h = harness("share");
  let session = h.login();
  h.select_profile();
  let token = h.stored("desktop").unwrap();
  let share = h
    .auth
    .create_connection_share(
      &json!({
        "access_token": session["access_token"],
        "target_client_type": "native",
        "encrypted_device_setup": SETUP,
        "client_type": "desktop",
        "client_address": ADDR,
      }),
      |prompt| {
        let message = prompt.text(None);
        assert!(message.contains(ADDR_LC));
        assert!(message.contains("mobile device"));
        assert!(message.contains("encrypted device setup"));
        assert!(!message.contains(SETUP));
        assert!(!message.contains(token.as_str()));
        assert!(!message.contains(session["access_token"].as_str().unwrap()));
        true
      },
    )
    .unwrap();
  assert_eq!(share["target_client_type"], "native");
  assert!(share["deep_link_path"]
    .as_str()
    .unwrap()
    .starts_with("/accept-connection-sharing?"));
  let req = h.api.last_request();
  assert_eq!(req.body["native_refresh_token"], token.as_str());
  assert_eq!(req.body["encrypted_device_setup"], SETUP);
  assert_eq!(
    req.headers.get("authorization").map(String::as_str),
    Some("Bearer access-2")
  );
  assert_no_token_leak(&h.api, &share);

  // Without a proof, only the target goes into the request body.
  h.auth
    .create_connection_share(
      &json!({ "access_token": session["access_token"] }),
      |prompt| {
        let message = prompt.text(None);
        assert!(message.contains(ADDR_LC));
        assert!(message.contains("mobile device"));
        assert!(!message.contains("encrypted device setup"));
        true
      },
    )
    .unwrap();
  let body = h.api.last_request().body;
  assert_eq!(body, json!({ "target_client_type": "native" }));

  // Response for another target is refused.
  h.api.push_next(Canned {
    status: 201,
    body: json!({
      "connection_share_code": "c", "expires_at": "t", "address": ADDR_LC, "role": null,
      "target_client_type": "native", "deep_link_path": "/x",
    }),
    headers: vec![],
  });
  assert_eq!(
    h.auth
      .create_connection_share(&json!({ "target_client_type": "desktop" }), |_| true)
      .unwrap_err()
      .message(),
    "Native connection share response client type mismatch"
  );
  // A proof for a session that is not stored fails like Electron.
  assert_eq!(
    h.auth
      .create_connection_share(
        &json!({ "client_type": "native", "client_address": ADDR }),
        |_| true,
      )
      .unwrap_err()
      .message(),
    "Invalid session"
  );
}

#[test]
fn connection_share_requires_a_matching_selected_profile_and_fresh_approval() {
  let h = harness("share-confirmation");
  let session = h.login();
  let request = json!({
    "client_type": "desktop", "client_address": ADDR,
    "access_token": session["access_token"], "target_client_type": "desktop",
  });
  let before = h.api.requests().len();
  let unexpected =
    |_: crate::bridge::confirmation::Prompt| -> bool { panic!("unexpected connection prompt") };
  assert!(h
    .auth
    .create_connection_share(&request, unexpected)
    .is_err());
  h.select_profile();
  let mut other = request.clone();
  other["client_address"] = json!("0x00000000000000000000000000000000000000bb");
  assert!(h.auth.create_connection_share(&other, unexpected).is_err());

  let canceled = h
    .auth
    .create_connection_share(&request, |prompt| {
      let message = prompt.text(None);
      assert!(message.contains(ADDR_LC));
      assert!(message.contains("another computer"));
      assert!(h
        .auth
        .create_connection_share(&request, unexpected)
        .is_err());
      false
    })
    .unwrap_err();
  assert_eq!(canceled.message(), "Connection sharing canceled");
  let changed = h
    .auth
    .create_connection_share(&request, |_| {
      h.auth
        .save_profiles(&json!({ "version": 1, "accounts": [], "activeAddress": null }))
        .unwrap();
      true
    })
    .unwrap_err();
  assert_eq!(changed.message(), "Invalid session");
  assert_eq!(h.api.requests().len(), before);
}

#[test]
fn connection_share_checks_the_confirmed_account_without_a_source_proof() {
  let h = harness("share-account");
  let session = h.login();
  h.select_profile();
  let request = json!({ "access_token": session["access_token"] });
  let before = h.api.requests().len();
  assert!(h.auth.create_connection_share(&request, |_| false).is_err());
  assert_eq!(h.api.requests().len(), before);
  h.api.push_next(Canned {
    status: 201,
    body: json!({
      "connection_share_code": "c", "expires_at": "t", "role": null,
      "address": "0x00000000000000000000000000000000000000bb",
      "target_client_type": "native", "deep_link_path": "/x",
    }),
    headers: vec![],
  });
  assert_eq!(
    h.auth
      .create_connection_share(&request, |_| true)
      .unwrap_err()
      .message(),
    "Invalid session"
  );
}

#[test]
fn redeem_stores_the_new_session() {
  let h = harness("redeem");
  let session = h.login();
  h.select_profile();
  let share = h
    .auth
    .create_connection_share(
      &json!({
        "access_token": session["access_token"],
        "target_client_type": "desktop",
        "encrypted_device_setup": SETUP,
      }),
      |_| true,
    )
    .unwrap();
  h.auth
    .remove_refresh_token(&json!({ "client_address": ADDR }))
    .unwrap();
  assert!(h.stored("desktop").is_none());
  let redeemed = h
    .auth
    .redeem_connection_share(&json!({
      "access_token": null,
      "connection_share_code": share["connection_share_code"],
      "target_client_type": "desktop",
    }))
    .unwrap();
  assert_eq!(redeemed["native_refresh_token"], "");
  assert_eq!(redeemed["encrypted_device_setup"], SETUP);
  assert_no_token_leak(&h.api, &redeemed);
  assert_eq!(h.stored("desktop"), h.api.session_token("desktop", ADDR));
  assert!(!h.api.last_request().headers.contains_key("authorization"));
  // Unknown (or already redeemed) codes keep the API status.
  assert_eq!(
    h.auth
      .redeem_connection_share(&json!({ "connection_share_code": "SHARE999" }))
      .unwrap_err(),
    AuthError::Api {
      status: 401,
      message: "Invalid connection share code".into(),
      retry_after: None
    }
  );
}

#[test]
fn profiles_round_trip_and_drop_signed_out_accounts() {
  let h = harness("profiles");
  let session = h.login();
  let other = "0x00000000000000000000000000000000000000bb";
  let state = json!({
    "version": 1,
    "accounts": [
      { "address": ADDR, "role": null, "jwt": session["access_token"], "profileId": "p1",
        "profileHandle": "h1", "authSessionVersion": "v2", "refreshToken": null },
      { "address": other, "role": null, "jwt": "legacy", "profileId": null,
        "profileHandle": null, "authSessionVersion": null, "refreshToken": null },
    ],
    "activeAddress": ADDR,
  });
  let restored = h.auth.restore_profiles(&state).unwrap();
  assert_eq!(restored["accounts"].as_array().unwrap().len(), 2);
  assert_eq!(restored["activeAddress"], ADDR_LC);
  assert_eq!(restored["accounts"][0]["jwt"], session["access_token"]);
  assert_eq!(restored["accounts"][1]["address"], other);
  assert_eq!(restored["accounts"][1]["jwt"], "legacy");
  assert_no_token_leak(&h.api, &restored);
  // Saved: a fresh page state is ignored on the next restore.
  let empty = json!({ "version": 1, "accounts": [], "activeAddress": null });
  assert_eq!(h.auth.restore_profiles(&empty).unwrap(), restored);
  // The website saves the restored accounts again on profile changes.
  // It needs both profiles for unread counts, even before switching.
  h.auth.save_profiles(&restored).unwrap();
  let mut switched = h.auth.restore_profiles(&empty).unwrap();
  assert_eq!(switched, restored);
  switched["activeAddress"] = json!(other);
  h.auth.save_profiles(&switched).unwrap();
  let selected = h.auth.restore_profiles(&empty).unwrap();
  assert_eq!(selected["activeAddress"], other);
  assert_eq!(selected["accounts"][0]["jwt"], session["access_token"]);
  assert_eq!(selected["accounts"][0]["profileHandle"], "h1");
  assert_eq!(selected["accounts"][0]["authSessionVersion"], "v2");
  assert_eq!(selected["accounts"][1]["jwt"], "legacy");
  assert_no_token_leak(&h.api, &selected);
  h.auth.save_profiles(&restored).unwrap();
  assert_eq!(h.auth.restore_profiles(&empty).unwrap(), restored);
  // After logout the v2 account has no session and is dropped.
  h.auth
    .remove_refresh_token(&json!({ "client_address": ADDR }))
    .unwrap();
  h.auth.save_profiles(&restored).unwrap();
  let after = h.auth.restore_profiles(&empty).unwrap();
  assert_eq!(after["accounts"].as_array().unwrap().len(), 1);
  assert_eq!(after["accounts"][0]["address"], other);
  assert_eq!(after["activeAddress"], Value::Null);
  assert_eq!(after["accounts"][0]["jwt"], "legacy");
  assert_no_token_leak(&h.api, &after);
  assert!(h.auth.check_restart_allowed().is_err());
  // Profile file on disk holds ciphertext only.
  let text = std::fs::read_to_string(h.auth.profiles().file()).unwrap();
  assert!(!text.contains("legacy") && !text.contains(other));
  h.auth.save_profiles(&empty).unwrap();
  assert_eq!(h.auth.restore_profiles(&state).unwrap(), empty);
}

#[test]
fn unavailable_store_fails_closed_before_calling_the_api() {
  let h = harness("unavailable");
  h.store.set_unavailable(true);
  assert!(!h.auth.is_available());
  let sig = h.api.issue_nonce(ADDR);
  let err = h
    .auth
    .session_login(
      &json!({ "server_signature": sig, "client_signature": "x", "client_address": ADDR }),
    )
    .unwrap_err();
  assert_eq!(err.message(), "Native auth secure storage is unavailable");
  assert_eq!(
    h.auth
      .session_refresh(&json!({ "client_address": ADDR }))
      .unwrap_err()
      .message(),
    "Native auth secure storage is unavailable"
  );
  assert!(h.api.requests().is_empty());
}

#[test]
fn transport_failures_and_missing_endpoint() {
  let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://127.0.0.1:{}", dead.local_addr().unwrap().port());
  drop(dead);
  let dir = std::env::temp_dir().join(format!("desktop-6529-auth-dead-{}", std::process::id()));
  let store = Arc::new(MemoryStore::new());
  let auth = NativeAuth::new(Ok(ApiClient::new(base)), store.clone(), &dir);
  let err = auth
    .session_login(
      &json!({ "server_signature": "s", "client_signature": "x", "client_address": ADDR }),
    )
    .unwrap_err();
  assert!(
    matches!(&err, AuthError::Message(m) if m.starts_with("Network error")),
    "{err:?}"
  );

  let auth = NativeAuth::new(Err("API endpoint is not configured".into()), store, &dir);
  assert_eq!(
    auth
      .restore_profiles(&json!({ "version": 1, "accounts": [] }))
      .unwrap_err()
      .message(),
    "API endpoint is not configured"
  );
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn log_redaction_hides_token_like_runs() {
  let token = "f".repeat(128);
  let line = redact_for_log(&format!("Invalid refresh token {token} for 0xabc"));
  assert_eq!(line, "Invalid refresh token [redacted] for 0xabc");
  assert_eq!(redact_for_log("Invalid session"), "Invalid session");
}

/// Standalone mock API for the end-to-end run against the app:
/// `MOCK_API_PORT=4529 <test binary> serve_mock_api --ignored --nocapture`.
#[test]
#[ignore = "runs forever; start it by hand for the end-to-end check"]
fn serve_mock_api() {
  let port = std::env::var("MOCK_API_PORT")
    .ok()
    .and_then(|p| p.parse().ok())
    .unwrap_or(0);
  let api = MockApi::start(port);
  println!("MOCK_API {}", api.base);
  loop {
    std::thread::park();
  }
}
