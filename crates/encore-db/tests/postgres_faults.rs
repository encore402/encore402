use encore_db::{
    DbError, EncoreDb, LockReceiptResult, NewPaymentReservation, NewPendingReceipt,
    ReserveReservationResult,
};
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
        execution_mode: "compute_before_settle".to_string(),
        compute_units: 1,
        compute_count: 1,
        payload_ready: true,
        payload_ciphertext: Some(enc.ciphertext),
        payload_nonce: Some(enc.nonce.to_vec()),
        payload_sha256: enc.sha256_hex,
        request_body_ciphertext: None,
        request_body_nonce: None,
        request_body_sha256: None,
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

#[tokio::test]
async fn postgres_reservation_single_flight_and_settle_before_compute_lifecycle() {
    let Some(db_url) = test_database_url() else {
        eprintln!("Skipping Postgres integration test (DATABASE_URL not set)");
        return;
    };

    let db = EncoreDb::connect(&db_url).await.expect("connect postgres");
    db.migrate().await.expect("run migrations");

    let cipher = PayloadCipher::from_bytes([0x24; 32]);
    let run_tag = Uuid::new_v4().simple().to_string();
    let payer = format!("GPAYER{}", &run_tag[..48.min(run_tag.len())]);
    let payer = if payer.len() > 56 {
        payer[..56].to_string()
    } else {
        payer
    };
    let nonce_a = (Uuid::new_v4().as_u128() & 0x7fff_ffff_ffff) as i64 + 1000;
    let auth_fp_a = compute_sha256_hex(format!("res-auth-a-{run_tag}").as_bytes());
    let job_body = br#"{"input":"hello","limit":3}"#;
    let fp_post_a = encore_receipt::compute_request_fingerprint_v2(
        "POST",
        "/api/jobs",
        None,
        Some("application/json"),
        job_body,
    );
    let fp_post_b = encore_receipt::compute_request_fingerprint_v2(
        "POST",
        "/api/jobs",
        None,
        Some("application/json"),
        br#"{"input":"changed","limit":3}"#,
    );

    let reservation = |payment_id: &str, fp: &str, nonce: i64, auth_fp: &str, max_active: i64| {
        NewPaymentReservation {
            payment_id: payment_id.to_string(),
            auth_entry_fingerprint: auth_fp.to_string(),
            payer_address: payer.clone(),
            auth_nonce: nonce,
            request_fingerprint: fp.to_string(),
            execution_mode: "settle_before_compute".to_string(),
            compute_units: 1,
            ttl_seconds: 60,
            max_active_per_payer: max_active,
        }
    };

    // 1. Six concurrent identical reservations: exactly one Reserved, five in-flight, no compute.
    let payment_a = format!("job-res-{run_tag}");
    let input_a = reservation(&payment_a, &fp_post_a, nonce_a, &auth_fp_a, 4);
    let mut joins = Vec::new();
    for _ in 0..6 {
        let db_clone = db.clone();
        let input = input_a.clone();
        joins.push(tokio::spawn(async move {
            db_clone
                .reserve_payment(&input)
                .await
                .expect("reserve payment")
        }));
    }
    let mut reserved = 0usize;
    let mut in_flight = 0usize;
    for join in joins {
        match join.await.expect("join") {
            ReserveReservationResult::Reserved(_) => reserved += 1,
            ReserveReservationResult::SameRequestInFlight(_) => in_flight += 1,
            other => panic!("unexpected reservation outcome: {other:?}"),
        }
    }
    assert_eq!(reserved, 1, "exactly one executor may compute");
    assert_eq!(in_flight, 5, "duplicates must get the in-flight outcome");

    // 2. Same payment id, different body fingerprint => reuse conflict.
    let conflict = db
        .reserve_payment(&reservation(&payment_a, &fp_post_b, nonce_a, &auth_fp_a, 4))
        .await
        .expect("conflicting reserve");
    assert!(matches!(
        conflict,
        ReserveReservationResult::DifferentRequest(_)
    ));

    // 3. Different payment id reusing the same authorization => duplicate authorization.
    let dup = db
        .reserve_payment(&reservation(
            &format!("job-dup-{run_tag}"),
            &fp_post_a,
            nonce_a + 1,
            &auth_fp_a,
            4,
        ))
        .await
        .expect("duplicate auth reserve");
    assert!(matches!(
        dup,
        ReserveReservationResult::DuplicateAuthorization(_)
    ));

    // 4. Per-payer active cap => PayerLimitReached for a fresh authorization.
    let payment_c = format!("job-cap-{run_tag}");
    let auth_fp_c = compute_sha256_hex(format!("res-auth-c-{run_tag}").as_bytes());
    let capped = db
        .reserve_payment(&reservation(
            &payment_c,
            &fp_post_a,
            nonce_a + 2,
            &auth_fp_c,
            1,
        ))
        .await
        .expect("capped reserve");
    assert!(matches!(
        capped,
        ReserveReservationResult::PayerLimitReached {
            active: 1,
            max_active: 1
        }
    ));

    // 5. Definitive failure releases the slot: after release, the capped reservation succeeds.
    assert!(db.release_reservation(&payment_a).await.expect("release"));
    let admitted = db
        .reserve_payment(&reservation(
            &payment_c,
            &fp_post_a,
            nonce_a + 2,
            &auth_fp_c,
            1,
        ))
        .await
        .expect("reserve after release");
    let ReserveReservationResult::Reserved(reservation_record) = admitted else {
        panic!("expected Reserved after release, got {admitted:?}")
    };
    assert_eq!(reservation_record.status, "active");
    assert_eq!(reservation_record.execution_mode, "settle_before_compute");

    // 6. Settle-before-compute receipt lifecycle: pending -> paid_pending_execution ->
    //    paid_upstream_failed -> retry claim -> paid with payload and compute_count 1.
    let body_enc = cipher
        .encrypt(job_body, &format!("request_body:{payment_a}"))
        .expect("encrypt body");
    let sbc_receipt = NewPendingReceipt {
        payment_id: payment_a.clone(),
        payer_address: payer.clone(),
        recipient_address: "GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK".to_string(),
        network: "stellar:testnet".to_string(),
        asset_contract: "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA".to_string(),
        amount_stroops: 100_000,
        request_fingerprint: fp_post_a.clone(),
        auth_nonce: nonce_a,
        signature_expiration_ledger: 6_400_000,
        auth_entry_fingerprint: auth_fp_a.clone(),
        auth_intent_fingerprint: format!("intent-{auth_fp_a}"),
        start_ledger: 6_303_640,
        execution_mode: "settle_before_compute".to_string(),
        compute_units: 2,
        compute_count: 0,
        payload_ready: false,
        payload_ciphertext: None,
        payload_nonce: None,
        payload_sha256: String::new(),
        request_body_ciphertext: Some(body_enc.ciphertext),
        request_body_nonce: Some(body_enc.nonce.to_vec()),
        request_body_sha256: Some(compute_sha256_hex(job_body)),
        retention_seconds: 600,
    };
    let sbc_lock = db
        .lock_pending_receipt(&sbc_receipt)
        .await
        .expect("lock sbc receipt");
    let LockReceiptResult::Created(sbc_rec) = sbc_lock else {
        panic!("expected fresh SBC receipt creation")
    };
    assert!(!sbc_rec.payload_ready);
    assert_eq!(sbc_rec.compute_count, 0);

    // compute_before_settle-only transition must not fire for SBC receipts.
    let tx_hash = compute_sha256_hex(format!("tx-sbc-{run_tag}").as_bytes());
    let cbs_transition = db
        .mark_paid_atomic(&payment_a, "stellar:testnet", &tx_hash, 6_303_650, 0)
        .await
        .expect("cbs-only transition attempt");
    assert!(
        !cbs_transition,
        "mark_paid_atomic must not complete SBC receipts"
    );

    // Reconciler confirms settlement -> single-flight execution claim.
    assert!(
        db.mark_paid_pending_execution(&payment_a, "stellar:testnet", &tx_hash, 6_303_650, 0)
            .await
            .expect("mark paid pending execution"),
        "first settlement confirmation must win"
    );
    let pending_rec = db
        .get_receipt(&payment_a)
        .await
        .expect("get receipt")
        .expect("receipt exists");
    assert_eq!(pending_rec.status, "paid_pending_execution");
    assert!(
        !pending_rec.payload_ready,
        "placeholder payload must not exist"
    );

    // Upstream compute failure is honest and repay-free.
    assert!(
        db.fail_paid_execution(&payment_a, "simulated upstream failure")
            .await
            .expect("fail execution")
    );
    let failed_rec = db
        .get_receipt(&payment_a)
        .await
        .expect("get failed receipt")
        .expect("receipt exists");
    assert_eq!(failed_rec.status, "paid_upstream_failed");
    assert_eq!(
        failed_rec.last_error.as_deref(),
        Some("simulated upstream failure")
    );

    // Replaying the identical request retries execution without any settlement.
    assert!(
        db.claim_paid_execution_retry(&payment_a)
            .await
            .expect("claim retry")
    );
    let result_enc = cipher
        .encrypt(br#"{"job_id":"job_x","compute_count":1}"#, &payment_a)
        .expect("encrypt result");
    assert!(
        db.complete_paid_execution(
            &payment_a,
            &result_enc.ciphertext,
            &result_enc.nonce,
            &result_enc.sha256_hex,
        )
        .await
        .expect("complete execution")
    );
    let paid_rec = db
        .get_receipt(&payment_a)
        .await
        .expect("get paid receipt")
        .expect("receipt exists");
    assert_eq!(paid_rec.status, "paid");
    assert!(paid_rec.payload_ready);
    assert_eq!(paid_rec.compute_count, 1);
    assert_eq!(paid_rec.settled_tx_hash.as_deref(), Some(tx_hash.as_str()));
    assert_eq!(
        paid_rec.request_body_sha256.as_deref(),
        Some(compute_sha256_hex(job_body).as_str())
    );
}

#[tokio::test]
async fn postgres_rollback_image_with_migrations_0004_and_0005_keeps_boot_compatibility() {
    use sqlx::Connection;
    use sqlx::migrate::{MigrateError, Migrator};
    use std::borrow::Cow;

    let Some(db_url) = test_database_url() else {
        eprintln!("Skipping Postgres rollback compatibility test (DATABASE_URL not set)");
        return;
    };

    let db = EncoreDb::connect(&db_url).await.expect("connect postgres");
    db.migrate().await.expect("current image migrates to head");
    let pool = db.pool().clone();

    let embedded = sqlx::migrate!("../../db/migrations");
    assert!(
        embedded.migrations.iter().any(|m| m.version == 4),
        "embedded migrations must include 0004"
    );
    assert!(
        embedded.migrations.iter().any(|m| m.version == 5),
        "embedded migrations must include 0005"
    );
    let previous_image = Migrator {
        migrations: Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|m| m.version <= 3)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    let pre_0005_image = Migrator {
        migrations: Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|m| m.version <= 4)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    let rollback_image = Migrator {
        migrations: Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|m| m.version <= 5)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };

    // Each migrator uses its own connection: SQLx 0.8 returns VersionMissing
    // before unlocking its advisory lock, so a pooled connection would keep the
    // lock held and block the next migrator run.
    let mut previous_conn = sqlx::PgConnection::connect(&db_url)
        .await
        .expect("connect previous-image connection");
    let missing = previous_image
        .run_direct(&mut previous_conn)
        .await
        .expect_err("previous image without 0004 must be rejected after 0004 is applied");
    previous_conn
        .close()
        .await
        .expect("close previous-image connection");
    assert!(
        matches!(missing, MigrateError::VersionMissing(4)),
        "expected VersionMissing(4), got {missing:?}"
    );

    let mut pre_0005_conn = sqlx::PgConnection::connect(&db_url)
        .await
        .expect("connect pre-0005 connection");
    let missing_0005 = pre_0005_image
        .run_direct(&mut pre_0005_conn)
        .await
        .expect_err("image embedding only through 0004 must be rejected after 0005 is applied");
    pre_0005_conn
        .close()
        .await
        .expect("close pre-0005 connection");
    assert!(
        matches!(missing_0005, MigrateError::VersionMissing(5)),
        "expected VersionMissing(5), got {missing_0005:?}"
    );

    let mut rollback_conn = sqlx::PgConnection::connect(&db_url)
        .await
        .expect("connect rollback-image connection");
    rollback_image
        .run_direct(&mut rollback_conn)
        .await
        .expect("rollback image embedding 0004 and 0005 must start against a migrated schema");
    rollback_conn
        .close()
        .await
        .expect("close rollback-image connection");

    let (data_type, is_nullable, column_default): (String, String, Option<String>) =
        sqlx::query_as(
            "SELECT data_type, is_nullable, column_default FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = 'receipts' \
             AND column_name = 'status_history'",
        )
        .fetch_one(&pool)
        .await
        .expect("status_history column exists");
    assert_eq!(data_type, "jsonb");
    assert_eq!(is_nullable, "NO");
    assert_eq!(column_default.as_deref(), Some("'[]'::jsonb"));
}

#[tokio::test]
async fn postgres_migration_0005_backfills_legacy_status_history() {
    let Some(db_url) = test_database_url() else {
        eprintln!("Skipping Postgres backfill test (DATABASE_URL not set)");
        return;
    };

    let db = EncoreDb::connect(&db_url).await.expect("connect postgres");
    db.migrate().await.expect("migrate postgres");
    let pool = db.pool().clone();
    let mut tx = pool.begin().await.expect("begin backfill transaction");

    let prefix = format!("backfill-test-{}", Uuid::new_v4());
    let cases: [(&str, &[&str]); 7] = [
        ("pending_settle", &["pending_settle"]),
        (
            "unknown_do_not_repay",
            &["pending_settle", "unknown_do_not_repay"],
        ),
        (
            "paid_pending_execution",
            &["pending_settle", "paid_pending_execution"],
        ),
        (
            "paid_upstream_failed",
            &[
                "pending_settle",
                "paid_pending_execution",
                "paid_upstream_failed",
            ],
        ),
        (
            "paid",
            &["pending_settle", "paid_pending_execution", "paid"],
        ),
        ("escalated", &["pending_settle", "escalated"]),
        ("expired", &["pending_settle", "expired"]),
    ];
    for (idx, (status, _)) in cases.iter().enumerate() {
        let payment_id = format!("{prefix}-{status}");
        let fingerprint = format!("{prefix}-fp-{idx}");
        let auth_fp = format!("{prefix}-auth-{idx}");
        sqlx::query(
            "INSERT INTO receipts (\
                payment_id, payer_address, recipient_address, network, asset_contract, \
                amount_stroops, request_fingerprint, auth_nonce, signature_expiration_ledger, \
                auth_entry_fingerprint, auth_intent_fingerprint, start_ledger, status, \
                payload_sha256, payload_expires_at, created_at, updated_at, status_history\
             ) VALUES (\
                $1, 'GCRWBOHYPV4GHBFLQNCUULQC3HPPEBDONWER3DJOPGXEPEVCKFNPNWER', \
                'GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK', 'stellar:testnet', \
                'CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA', \
                100000, $2, $3, 6400000, $4, $2, 6300000, $5, \
                'sha256:backfill', TIMESTAMPTZ '2026-01-01 01:00:00+00', \
                TIMESTAMPTZ '2026-01-01 00:00:00+00', TIMESTAMPTZ '2026-01-01 00:05:00+00', \
                '[]'::jsonb\
             )",
        )
        .bind(&payment_id)
        .bind(&fingerprint)
        .bind(700_000_000_i64 + idx as i64)
        .bind(&auth_fp)
        .bind(*status)
        .execute(&mut *tx)
        .await
        .expect("insert legacy receipt");
    }

    // A receipt that already recorded transitions must be left untouched.
    let recorded_id = format!("{prefix}-recorded");
    let recorded_history = r#"[{"status":"pending_settle","at":"2026-01-01T00:00:00+00:00"}]"#;
    sqlx::query(
        "INSERT INTO receipts (\
            payment_id, payer_address, recipient_address, network, asset_contract, \
            amount_stroops, request_fingerprint, auth_nonce, signature_expiration_ledger, \
            auth_entry_fingerprint, auth_intent_fingerprint, start_ledger, status, \
            payload_sha256, payload_expires_at, status_history\
         ) VALUES (\
            $1, 'GCRWBOHYPV4GHBFLQNCUULQC3HPPEBDONWER3DJOPGXEPEVCKFNPNWER', \
            'GBOB7J5RBWILGEQ6HAXZLSOLZZN5GKFZWGXARK6NKB6XKCIIHF2YJUNK', 'stellar:testnet', \
            'CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA', \
            100000, $2, 799999999, 6400000, $3, $2, 6300000, 'unknown_do_not_repay', \
            'sha256:backfill', TIMESTAMPTZ '2026-01-01 01:00:00+00', $4::jsonb\
         )",
    )
    .bind(&recorded_id)
    .bind(format!("{prefix}-fp-recorded"))
    .bind(format!("{prefix}-auth-recorded"))
    .bind(recorded_history)
    .execute(&mut *tx)
    .await
    .expect("insert receipt with recorded history");

    sqlx::query(include_str!(
        "../../../db/migrations/0005_backfill_receipt_status_history.sql"
    ))
    .execute(&mut *tx)
    .await
    .expect("run 0005 backfill");

    for (status, expected) in cases {
        let payment_id = format!("{prefix}-{status}");
        let history: serde_json::Value =
            sqlx::query_scalar("SELECT status_history FROM receipts WHERE payment_id = $1")
                .bind(&payment_id)
                .fetch_one(&mut *tx)
                .await
                .expect("fetch backfilled status_history");
        let entries = history.as_array().expect("status_history array");
        let statuses: Vec<&str> = entries
            .iter()
            .map(|entry| entry["status"].as_str().expect("entry status"))
            .collect();
        assert_eq!(statuses, expected, "backfill sequence for {status}");
        for entry in entries {
            let at = entry["at"].as_str().expect("entry at timestamp");
            assert!(!at.is_empty(), "empty at timestamp for {status}: {entry}");
        }
        assert_eq!(
            entries.first().expect("first entry")["at"].as_str(),
            Some("2026-01-01T00:00:00+00:00"),
            "first transition must use created_at for {status}"
        );
    }

    let unchanged: serde_json::Value =
        sqlx::query_scalar("SELECT status_history FROM receipts WHERE payment_id = $1")
            .bind(&recorded_id)
            .fetch_one(&mut *tx)
            .await
            .expect("fetch recorded status_history");
    assert_eq!(
        unchanged,
        serde_json::from_str::<serde_json::Value>(recorded_history)
            .expect("parse recorded history")
    );

    tx.rollback().await.expect("rollback backfill transaction");
}
