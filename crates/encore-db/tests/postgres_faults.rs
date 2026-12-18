use encore_db::{DbError, EncoreDb, LockReceiptResult, NewPendingReceipt};
use encore_receipt::{PayloadCipher, compute_request_fingerprint, compute_sha256_hex};
use uuid::Uuid;

fn test_database_url() -> Option<String> {
    std::env::var("DATABASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn sample_receipt(
    payment_id: &str,
    request_fp: &str,
    auth_nonce: i64,
    auth_fp: &str,
    cipher: &PayloadCipher,
    payload: &[u8],
    retention_seconds: i64,
) -> NewPendingReceipt {
    let enc = cipher.encrypt(payload, payment_id).expect("encrypt");
    NewPendingReceipt {
        payment_id: payment_id.to_string(),
        payer_address: "GCRWBOHYPV4GHBFLQNCUULQC3HPPEBDONWER3DJOPGXEPEVCKFNPNWER".to_string(),
        recipient_address: "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK".to_string(),
        network: "stellar:testnet".to_string(),
        asset_contract: "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA".to_string(),
        amount_stroops: 100_000,
        request_fingerprint: request_fp.to_string(),
        auth_nonce,
        signature_expiration_ledger: 6_400_000,
        auth_entry_fingerprint: auth_fp.to_string(),
        auth_intent_fingerprint: format!("intent-{auth_fp}"),
        start_ledger: 6_303_640,
        payload_ciphertext: enc.ciphertext,
        payload_nonce: enc.nonce.to_vec(),
        payload_sha256: enc.sha256_hex,
        retention_seconds,
    }
}

#[tokio::test]
async fn postgres_concurrency_restart_conflict_and_retention() {
    let Some(db_url) = test_database_url() else {
        eprintln!("Skipping Postgres integration test (DATABASE_URL not set)");
        return;
    };

    let db = EncoreDb::connect(&db_url).await.expect("connect postgres");
    db.migrate().await.expect("run migrations");

    let cipher = PayloadCipher::from_bytes([0x42; 32]);
    let run_tag = Uuid::new_v4().simple().to_string();
    let payment_a = format!("pay-a-{run_tag}");
    let fp_fee_stats = compute_request_fingerprint("GET", "/api/fee-stats", None);
    let fp_ledger_head = compute_request_fingerprint("GET", "/api/ledger-head", None);
    let nonce_a = (Uuid::new_v4().as_u128() & 0x7fff_ffff_ffff) as i64 + 1000;
    let auth_fp_a = compute_sha256_hex(format!("auth-a-{run_tag}").as_bytes());
    let payload_bytes = br#"{"p50":"100","p95":"250","ledger":6303643}"#;

    // 1. Lock pending receipt before /settle.
    let rec_input = sample_receipt(
        &payment_a,
        &fp_fee_stats,
        nonce_a,
        &auth_fp_a,
        &cipher,
        payload_bytes,
        600,
    );
    let created = db
        .lock_pending_receipt(&rec_input)
        .await
        .expect("lock pending receipt");
    assert!(matches!(created, LockReceiptResult::Created(_)));

    // Idempotent retry with identical payment_id + request_fingerprint returns Existing.
    let retry = db
        .lock_pending_receipt(&rec_input)
        .await
        .expect("idempotent retry");
    assert!(matches!(retry, LockReceiptResult::Existing(_)));

    // Conflicting request for the same payment_id MUST be rejected.
    let mut conflict_input = rec_input.clone();
    conflict_input.request_fingerprint = fp_ledger_head.clone();
    let conflict_err = db
        .lock_pending_receipt(&conflict_input)
        .await
        .expect_err("must reject conflicting request_fingerprint");
    assert!(matches!(conflict_err, DbError::RequestConflict { .. }));

    // Reusing the same Soroban authorization under a different payment_id MUST be rejected.
    let mut dup_auth = rec_input.clone();
    dup_auth.payment_id = format!("pay-dup-{run_tag}");
    let dup_err = db
        .lock_pending_receipt(&dup_auth)
        .await
        .expect_err("must reject duplicate authorization");
    assert!(matches!(dup_err, DbError::DuplicateAuthorization(_)));

    // 2. Simulate /settle reply lost + full DB pool restart.
    let unknown = db
        .mark_unknown_do_not_repay(&payment_a, Some("simulated 504 reply drop"))
        .await
        .expect("mark unknown");
    assert_eq!(unknown.status, "unknown_do_not_repay");
    drop(db);

    // Reconnect fresh pool (proves survival across seller/worker restart).
    let db = EncoreDb::connect(&db_url)
        .await
        .expect("reconnect postgres after restart");
    let pending = db
        .list_pending_for_reconcile(100)
        .await
        .expect("list pending after restart");
    assert!(pending.iter().any(|r| r.payment_id == payment_a));

    // 3. Concurrent mark_paid_atomic race: 8 parallel workers attempt transition -> ONLY 1 wins!
    let tx_hash_a = compute_sha256_hex(format!("tx-a-{run_tag}").as_bytes());
    let mut handles = Vec::new();
    for _ in 0..8 {
        let db_clone = db.clone();
        let pid = payment_a.clone();
        let txh = tx_hash_a.clone();
        handles.push(tokio::spawn(async move {
            db_clone
                .mark_paid_atomic(&pid, "stellar:testnet", &txh, 6_303_643, 0)
                .await
                .expect("atomic mark paid")
        }));
    }
    let mut wins = 0usize;
    for h in handles {
        if h.await.expect("join") {
            wins += 1;
        }
    }
    assert_eq!(
        wins, 1,
        "exactly one concurrent reconciler may transition receipt to paid"
    );

    // Decrypt stored payload and verify SHA-256 integrity.
    let paid = db
        .get_receipt(&payment_a)
        .await
        .expect("get paid")
        .expect("exists");
    assert_eq!(paid.status, "paid");
    let pt = cipher
        .decrypt(
            paid.payload_ciphertext.as_deref().expect("ciphertext"),
            paid.payload_nonce.as_deref().expect("nonce"),
            &payment_a,
        )
        .expect("decrypt stored payload");
    assert_eq!(pt, payload_bytes);
    assert_eq!(compute_sha256_hex(&pt), paid.payload_sha256);

    // 4. Concurrent single-use ownership challenge consumption -> ONLY 1 succeeds!
    let challenge = db
        .create_recovery_challenge(&payment_a, &paid.payer_address, "encore402.local", 120)
        .await
        .expect("create challenge");
    let mut ch_handles = Vec::new();
    for _ in 0..5 {
        let db_clone = db.clone();
        let nonce = challenge.challenge_nonce.clone();
        let pid = payment_a.clone();
        let payer = paid.payer_address.clone();
        ch_handles.push(tokio::spawn(async move {
            db_clone
                .consume_recovery_challenge(&nonce, &pid, &payer, "encore402.local")
                .await
                .is_ok()
        }));
    }
    let mut ch_wins = 0usize;
    for h in ch_handles {
        if h.await.expect("join") {
            ch_wins += 1;
        }
    }
    assert_eq!(
        ch_wins, 1,
        "ownership challenge must be strictly single-use"
    );

    // 5. Retention purge wipes ciphertext on expired receipts while keeping receipt status row.
    let payment_exp = format!("pay-exp-{run_tag}");
    let nonce_exp = nonce_a + 1;
    let auth_fp_exp = compute_sha256_hex(format!("auth-exp-{run_tag}").as_bytes());
    let exp_input = sample_receipt(
        &payment_exp,
        &fp_fee_stats,
        nonce_exp,
        &auth_fp_exp,
        &cipher,
        payload_bytes,
        -5, // already expired
    );
    db.lock_pending_receipt(&exp_input)
        .await
        .expect("lock expired test receipt");
    let purged = db
        .purge_expired_payloads()
        .await
        .expect("purge expired payloads");
    assert!(purged >= 1);

    let after_purge = db
        .get_receipt(&payment_exp)
        .await
        .expect("get after purge")
        .expect("minimum receipt row must remain to prevent double-charging");
    assert!(after_purge.payload_ciphertext.is_none());
    assert!(after_purge.payload_nonce.is_none());
    assert_eq!(after_purge.payload_sha256, exp_input.payload_sha256);
}

#[tokio::test]
async fn postgres_tenant_isolation_receipts_and_api_keys() {
    let Some(db_url) = test_database_url() else {
        eprintln!("Skipping Postgres tenant isolation test (DATABASE_URL not set)");
        return;
    };

    let db = EncoreDb::connect(&db_url).await.expect("connect postgres");
    db.migrate().await.expect("run migrations");

    let run_tag = Uuid::new_v4().simple().to_string();
    let wallet_a = format!("GA{}", &run_tag[..16]);
    let wallet_b = format!("GB{}", &run_tag[..16]);
    let default_pay_to = "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK";

    // 1. Upsert Tenant A and Tenant B.
    let tenant_a = db
        .upsert_tenant(&wallet_a, "freighter", default_pay_to, 600)
        .await
        .expect("upsert tenant A");
    assert!(tenant_a.tenant_id.starts_with("ten_"));
    assert_eq!(tenant_a.wallet_provider, "freighter");

    // Re-upserting same wallet preserves tenant_id and updates provider.
    let tenant_a_again = db
        .upsert_tenant(&wallet_a, "albedo", default_pay_to, 600)
        .await
        .expect("re-upsert tenant A");
    assert_eq!(tenant_a_again.tenant_id, tenant_a.tenant_id);
    assert_eq!(tenant_a_again.wallet_provider, "albedo");

    let tenant_b = db
        .upsert_tenant(&wallet_b, "guest_testnet", default_pay_to, 600)
        .await
        .expect("upsert tenant B");
    assert_ne!(tenant_a.tenant_id, tenant_b.tenant_id);

    // 2. Tenant auth challenge pruning & atomic single-use consumption.
    let ch1 = db
        .create_tenant_auth_challenge(&wallet_a, "encore402.local", 120)
        .await
        .expect("create challenge 1");
    let ch2 = db
        .create_tenant_auth_challenge(&wallet_a, "encore402.local", 120)
        .await
        .expect("create challenge 2 prunes challenge 1");
    assert!(
        matches!(
            db.consume_tenant_auth_challenge(&ch1.nonce, &wallet_a, "encore402.local")
                .await,
            Err(DbError::ChallengeInvalid(_))
        ),
        "older unconsumed challenge for same wallet must be pruned"
    );
    // Wrong wallet cannot consume challenge.
    assert!(matches!(
        db.consume_tenant_auth_challenge(&ch2.nonce, &wallet_b, "encore402.local")
            .await,
        Err(DbError::ChallengeInvalid(_))
    ));
    // Concurrent consumption: only 1 wins.
    let mut handles = Vec::new();
    for _ in 0..5 {
        let db_clone = db.clone();
        let nonce = ch2.nonce.clone();
        let wal = wallet_a.clone();
        handles.push(tokio::spawn(async move {
            db_clone
                .consume_tenant_auth_challenge(&nonce, &wal, "encore402.local")
                .await
                .is_ok()
        }));
    }
    let mut wins = 0usize;
    for h in handles {
        if h.await.expect("join") {
            wins += 1;
        }
    }
    assert_eq!(wins, 1, "tenant auth challenge must be strictly single-use");

    // 3. Settings update clamps retention to 60..=3600.
    let updated_a = db
        .update_tenant_settings(&tenant_a.tenant_id, Some("Alpha Desk"), None, Some(9999))
        .await
        .expect("update settings")
        .expect("tenant exists");
    assert_eq!(updated_a.display_name, "Alpha Desk");
    assert_eq!(updated_a.payload_retention_seconds, 3600);

    // 4. Tenant-scoped receipt isolation.
    let cipher = PayloadCipher::from_bytes([0x55; 32]);
    let fp = compute_request_fingerprint("GET", "/api/fee-stats", None);
    let base_nonce = (Uuid::new_v4().as_u128() & 0x7fff_ffff_ffff) as i64 + 5000;
    let pid_a = format!("pay-ten-a-{run_tag}");
    let pid_b = format!("pay-ten-b-{run_tag}");
    let rec_a = sample_receipt(
        &pid_a,
        &fp,
        base_nonce,
        &compute_sha256_hex(format!("auth-ten-a-{run_tag}").as_bytes()),
        &cipher,
        br#"{"tenant":"a"}"#,
        600,
    );
    let rec_b = sample_receipt(
        &pid_b,
        &fp,
        base_nonce + 1,
        &compute_sha256_hex(format!("auth-ten-b-{run_tag}").as_bytes()),
        &cipher,
        br#"{"tenant":"b"}"#,
        600,
    );
    db.lock_pending_receipt(&rec_a)
        .await
        .expect("lock receipt A");
    db.lock_pending_receipt(&rec_b)
        .await
        .expect("lock receipt B");

    assert!(
        db.attach_receipt_to_tenant(&pid_a, &tenant_a.tenant_id)
            .await
            .expect("attach A")
    );
    assert!(
        db.attach_receipt_to_tenant(&pid_b, &tenant_b.tenant_id)
            .await
            .expect("attach B")
    );
    // Tenant A cannot hijack Tenant B's receipt once attached.
    assert!(
        !db.attach_receipt_to_tenant(&pid_b, &tenant_a.tenant_id)
            .await
            .expect("hijack attempt must not overwrite")
    );

    let list_a = db
        .list_tenant_receipts(&tenant_a.tenant_id, 50)
        .await
        .expect("list A receipts");
    assert_eq!(list_a.len(), 1);
    assert_eq!(list_a[0].payment_id, pid_a);
    assert_eq!(
        list_a[0].tenant_id.as_deref(),
        Some(tenant_a.tenant_id.as_str())
    );

    let list_b = db
        .list_tenant_receipts(&tenant_b.tenant_id, 50)
        .await
        .expect("list B receipts");
    assert_eq!(list_b.len(), 1);
    assert_eq!(list_b[0].payment_id, pid_b);

    // 5. Tenant-scoped API key isolation.
    let key_a = db
        .create_tenant_api_key(
            &tenant_a.tenant_id,
            "Tenant A Prod",
            "enc_live_aaaa1111",
            &compute_sha256_hex(format!("key-a-{run_tag}").as_bytes()),
        )
        .await
        .expect("create key A");
    let key_b = db
        .create_tenant_api_key(
            &tenant_b.tenant_id,
            "Tenant B Prod",
            "enc_live_bbbb2222",
            &compute_sha256_hex(format!("key-b-{run_tag}").as_bytes()),
        )
        .await
        .expect("create key B");

    let keys_a = db
        .list_tenant_api_keys(&tenant_a.tenant_id)
        .await
        .expect("list keys A");
    assert_eq!(keys_a.len(), 1);
    assert_eq!(keys_a[0].key_id, key_a.key_id);

    // Tenant A MUST NOT be able to revoke Tenant B's API key!
    assert!(
        !db.revoke_tenant_api_key(&tenant_a.tenant_id, &key_b.key_id)
            .await
            .expect("cross-tenant revoke must return false")
    );
    let keys_b_after_cross_attempt = db
        .list_tenant_api_keys(&tenant_b.tenant_id)
        .await
        .expect("list keys B");
    assert!(keys_b_after_cross_attempt[0].revoked_at.is_none());

    // Tenant B CAN revoke its own API key (once).
    assert!(
        db.revoke_tenant_api_key(&tenant_b.tenant_id, &key_b.key_id)
            .await
            .expect("self revoke succeeds")
    );
    assert!(
        !db.revoke_tenant_api_key(&tenant_b.tenant_id, &key_b.key_id)
            .await
            .expect("second revoke returns false")
    );

    // 6. Verify per-tenant stats reflect isolated counts.
    let stats_a = db
        .get_tenant_stats(&tenant_a.tenant_id)
        .await
        .expect("stats A");
    assert_eq!(stats_a.total_receipts, 1);
    assert_eq!(stats_a.paid_receipts, 0);
    assert_eq!(stats_a.locked_receipts, 1);
    assert_eq!(stats_a.active_api_keys, 1);

    let stats_b = db
        .get_tenant_stats(&tenant_b.tenant_id)
        .await
        .expect("stats B");
    assert_eq!(stats_b.total_receipts, 1);
    assert_eq!(stats_b.active_api_keys, 0);
}
