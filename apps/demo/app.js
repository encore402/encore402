"use strict";

(() => {
  const POLL_INTERVAL_MS = 1500;
  const POLL_TIMEOUT_MS = 45000;
  const TX_HASH_RE = /^[0-9a-fA-F]{64}$/;

  const STATE_BADGES = {
    idle: { text: "○ [AWAL]", cls: "state-idle" },
    loading: { text: "◌ [MEMUAT]", cls: "state-loading" },
    pending: { text: "⏳ [TERTUNDA — JANGAN BAYAR LAGI]", cls: "state-pending" },
    paid: { text: "✓ [TERKONFIRMASI · PAID]", cls: "state-paid" },
    locked: { text: "🔒 [TERKUNCI · 409]", cls: "state-locked" },
    error: { text: "✕ [KESALAHAN]", cls: "state-error" },
  };

  const STEP_LABELS = {
    pending: "○ Menunggu",
    active: "◌ Berjalan",
    warning: "⏳ 202 Putus",
    done: "✓ Selesai",
    skipped: "— Dilewati",
    error: "✕ Gagal",
  };

  const appState = {
    endpoint: "/api/fee-stats",
    mode: "drop_reply",
    running: false,
    runSeq: 0,
    startedAtMs: null,
    startedAtIso: null,
    recoveredAtIso: null,
    recoveryElapsedMs: null,
    timerHandle: null,
    pollHandle: null,
    walletInfo: null,
    orderA: null,
    orderB: null,
    receiptA: null,
    receiptB: null,
    recoveryA: null,
    claimBResult: null,
    clientSha256A: null,
  };

  const el = (id) => document.getElementById(id);

  function setStatusBadge(node, key, customText) {
    if (!node) return;
    const spec = STATE_BADGES[key] || STATE_BADGES.idle;
    node.className = `status-badge ${spec.cls}`;
    node.textContent = customText || spec.text;
  }

  function setVerifyPill(node, key, text) {
    if (!node) return;
    const spec = STATE_BADGES[key] || STATE_BADGES.idle;
    node.className = `verify-pill ${spec.cls}`;
    node.textContent = text;
  }

  function setBanner(key, message) {
    const banner = el("run-banner");
    const badge = el("run-banner-badge");
    const msg = el("run-banner-message");
    if (!banner || !badge || !msg) return;
    banner.hidden = false;
    const spec = STATE_BADGES[key] || STATE_BADGES.idle;
    banner.className = `run-banner ${spec.cls}`;
    badge.className = `status-badge ${spec.cls}`;
    badge.textContent = spec.text;
    msg.textContent = message;
  }

  function setStepState(stepNumber, stateKey, customLabel) {
    const li = document.querySelector(`.pipe-step[data-step="${stepNumber}"]`);
    if (!li) return;
    li.setAttribute("data-state", stateKey);
    const labelNode = li.querySelector("[data-step-state]");
    if (labelNode) {
      labelNode.textContent = customLabel || STEP_LABELS[stateKey] || STEP_LABELS.pending;
    }
  }

  function resetPipeline() {
    for (let i = 1; i <= 5; i += 1) {
      setStepState(i, "pending");
    }
  }

  function formatDuration(ms) {
    if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) return "—";
    if (ms < 1000) return `${Math.round(ms)} ms`;
    const sec = (ms / 1000).toFixed(2).replace(".", ",");
    return `${Math.round(ms)} ms (${sec} dtk)`;
  }

  function formatShortDuration(ms) {
    if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) return "0,0 dtk";
    return `${(ms / 1000).toFixed(1).replace(".", ",")} dtk`;
  }

  function shortAddress(addr) {
    if (typeof addr !== "string" || addr.length < 14) return addr || "—";
    return `${addr.slice(0, 6)}…${addr.slice(-4)}`;
  }

  function formatStroopsUsdc(stroops) {
    if (typeof stroops === "number" && Number.isFinite(stroops)) {
      const usdc = (stroops / 10_000_000).toFixed(2).replace(".", ",");
      return `${usdc} USDC (${stroops.toLocaleString("id-ID")} stroops)`;
    }
    return "0,01 USDC (100.000 stroops)";
  }

  function safeTxLinks(txHash) {
    if (typeof txHash !== "string" || !TX_HASH_RE.test(txHash.trim())) {
      return null;
    }
    const clean = txHash.trim();
    return {
      expert: `https://stellar.expert/explorer/testnet/tx/${clean}`,
      lab: `https://lab.stellar.org/r/testnet/transaction/${clean}`,
    };
  }

  function updatePrimaryButtonLabel() {
    const label = el("primary-btn-label");
    if (!label) return;
    if (appState.running) return;
    const isFee = appState.endpoint === "/api/fee-stats";
    const isDrop = appState.mode === "drop_reply";
    if (isFee && isDrop) {
      label.textContent = "Beli laporan biaya & putuskan balasan (0,01 USDC)";
    } else if (!isFee && isDrop) {
      label.textContent = "Beli ledger head & putuskan balasan (0,01 USDC)";
    } else if (isFee && !isDrop) {
      label.textContent = "Beli laporan biaya — Normal 200 OK (0,01 USDC)";
    } else {
      label.textContent = "Beli ledger head — Normal 200 OK (0,01 USDC)";
    }
  }

  function startElapsedTimer() {
    stopElapsedTimer();
    const pill = el("live-elapsed-pill");
    const txt = el("live-elapsed-text");
    if (pill) pill.hidden = false;
    appState.timerHandle = window.setInterval(() => {
      if (appState.startedAtMs === null) return;
      const elapsed = performance.now() - appState.startedAtMs;
      if (txt) txt.textContent = formatShortDuration(elapsed);
      if (!appState.recoveryA && el("a-elapsed")) {
        el("a-elapsed").textContent = `${formatShortDuration(elapsed)} (memindai RPC...)`;
      }
    }, 100);
  }

  function stopElapsedTimer() {
    if (appState.timerHandle !== null) {
      window.clearInterval(appState.timerHandle);
      appState.timerHandle = null;
    }
  }

  function stopPolling() {
    if (appState.pollHandle !== null) {
      window.clearTimeout(appState.pollHandle);
      appState.pollHandle = null;
    }
  }

  async function fetchJson(url, options = {}) {
    const resp = await fetch(url, {
      ...options,
      headers: {
        Accept: "application/json",
        ...(options.body ? { "Content-Type": "application/json" } : {}),
        ...(options.headers || {}),
      },
    });
    const text = await resp.text();
    let json = null;
    if (text) {
      try {
        json = JSON.parse(text);
      } catch {
        json = { raw: text };
      }
    }
    return { status: resp.status, ok: resp.ok, json, rawText: text };
  }

  async function computeClientSha256Hex(payloadObj, rawPayloadText) {
    if (!window.crypto || !window.crypto.subtle) return null;
    try {
      const text =
        typeof rawPayloadText === "string"
          ? rawPayloadText
          : JSON.stringify(payloadObj);
      if (typeof text !== "string") return null;
      const encoded = new TextEncoder().encode(text);
      const buf = await window.crypto.subtle.digest("SHA-256", encoded);
      return Array.from(new Uint8Array(buf))
        .map((b) => b.toString(16).padStart(2, "0"))
        .join("");
    } catch {
      return null;
    }
  }

  function pickField(obj, keys) {
    if (!obj || typeof obj !== "object") return undefined;
    for (const k of keys) {
      if (obj[k] !== undefined && obj[k] !== null && obj[k] !== "") {
        return obj[k];
      }
    }
    if (obj.body && typeof obj.body === "object") {
      for (const k of keys) {
        if (obj.body[k] !== undefined && obj.body[k] !== null && obj.body[k] !== "") {
          return obj.body[k];
        }
      }
    }
    return undefined;
  }

  function normalizeOrder(raw, parentRun) {
    if (!raw || typeof raw !== "object") return null;
    const httpStatus = pickField(raw, ["http_status", "httpStatus", "status_code", "statusCode"]);
    const directPayload = pickField(raw, ["payload"]);
    const normalPayload =
      directPayload !== undefined
        ? directPayload
        : httpStatus === 200 && raw.body && typeof raw.body === "object"
          ? raw.body
          : undefined;

    return {
      payment_id: pickField(raw, ["payment_id", "paymentId"]),
      http_status: httpStatus,
      status: pickField(raw, ["status", "receipt_status"]),
      message: pickField(raw, ["message"]),
      amount_stroops: pickField(raw, ["amount_stroops", "amountStroops", "amount"]),
      payer:
        pickField(raw, ["payer", "payer_address"]) ||
        parentRun?.buyer_address ||
        undefined,
      recipient:
        pickField(raw, ["recipient", "recipient_address"]) ||
        parentRun?.seller_pay_to ||
        undefined,
      auth_nonce: pickField(raw, ["auth_nonce", "nonce"]),
      auth_entry_fingerprint: pickField(raw, [
        "auth_entry_fingerprint",
        "auth_fingerprint",
        "authFingerprint",
      ]),
      payload_sha256: pickField(raw, ["payload_sha256", "digest_before", "digest"]),
      start_ledger: pickField(raw, ["start_ledger", "startLedger"]),
      settled_tx_hash: pickField(raw, ["settled_tx_hash", "tx_hash", "txHash", "transaction"]),
      settled_ledger: pickField(raw, ["settled_ledger", "settledLedger", "ledger"]),
      compute_count: pickField(raw, ["compute_count", "computeCount"]),
      recovery_count: pickField(raw, ["recovery_count", "recoveryCount"]),
      payload: normalPayload,
      raw,
    };
  }

  function normalizeRecoverResponse(httpStatus, json) {
    const body =
      json && typeof json === "object" && json.body && typeof json.body === "object"
        ? json.body
        : json && typeof json === "object"
          ? json
          : {};
    const effectiveStatus =
      typeof json?.http_status === "number"
        ? json.http_status
        : typeof json?.claim_status === "number"
          ? json.claim_status
          : httpStatus;

    return {
      http_status: effectiveStatus,
      payment_id: body.payment_id ?? json?.payment_id ?? null,
      status: body.status ?? json?.status ?? null,
      message: body.message ?? json?.message ?? null,
      last_error: body.last_error ?? json?.last_error ?? null,
      payload_sha256: body.payload_sha256 ?? json?.payload_sha256 ?? null,
      digest_verified: Boolean(body.digest_verified ?? json?.digest_verified ?? false),
      settled_tx_hash: body.settled_tx_hash ?? json?.settled_tx_hash ?? null,
      settled_ledger: body.settled_ledger ?? json?.settled_ledger ?? null,
      compute_count: body.compute_count ?? json?.compute_count ?? null,
      recovery_count: body.recovery_count ?? json?.recovery_count ?? null,
      payload: body.payload ?? json?.payload ?? null,
      payload_raw: body.payload_raw ?? json?.payload_raw ?? null,
      raw: json,
    };
  }

  /* ---------------- WALLET STATUS ---------------- */
  async function loadWalletStatus() {
    const pill = el("wallet-status-pill");
    const sym = el("wallet-status-symbol");
    const txt = el("wallet-status-text");
    if (!pill || !sym || !txt) return;

    pill.className = "pill pill-wallet state-loading";
    sym.textContent = "◌";
    txt.textContent = "[MEMUAT] Memeriksa dompet uji...";

    try {
      const res = await fetchJson("/api/demo/status");
      if (res.ok && res.json) {
        appState.walletInfo = res.json;
        const addr =
          res.json.payer ||
          res.json.payer_address ||
          res.json.buyer_address ||
          res.json.public_key ||
          res.json.wallet ||
          "";
        const usdc =
          res.json.usdc_balance ??
          res.json.balance_usdc ??
          res.json.usdc ??
          null;
        const parts = ["[DOMPET SIAP]"];
        if (addr) parts.push(shortAddress(String(addr)));
        if (usdc !== null && usdc !== undefined && usdc !== "") {
          parts.push(`${usdc} USDC`);
        } else if (res.json.funded === true) {
          parts.push("Testnet Funded");
        } else if (res.json.funded === false) {
          parts.push("Auto-fund aktif");
        }
        pill.className = "pill pill-wallet state-paid";
        sym.textContent = "✓";
        txt.textContent = parts.join(" · ");
      } else if (res.status === 503) {
        pill.className = "pill pill-wallet state-pending";
        sym.textContent = "⏳";
        txt.textContent = "[OFFLINE] DEMO_BUYER_URL belum diatur";
      } else {
        pill.className = "pill pill-wallet state-error";
        sym.textContent = "✕";
        txt.textContent = `[KESALAHAN] Buyer HTTP ${res.status}`;
      }
    } catch {
      pill.className = "pill pill-wallet state-error";
      sym.textContent = "✕";
      txt.textContent = "[KESALAHAN] Gagal menghubungi seller";
    }
  }

  /* ---------------- HISTORICAL EVIDENCE PANEL ---------------- */
  async function loadEvidenceManifest() {
    const badge = el("evidence-status-badge");
    const body = el("evidence-body");
    const empty = el("evidence-empty");
    const emptyText = el("evidence-empty-text");

    try {
      const res = await fetchJson("/api/evidence/manifest");
      if (!res.ok || !res.json || !res.json.manifest) {
        setStatusBadge(badge, "idle", "○ [TIDAK TERSEDIA]");
        if (body) body.hidden = true;
        if (empty) empty.hidden = false;
        if (emptyText) {
          emptyText.textContent =
            res.status === 404
              ? "File evidence/manifest.json belum tersedia di direktori bukti server ini."
              : `Gagal memuat manifest bukti historis (HTTP ${res.status}).`;
        }
        return;
      }

      const manifest = res.json.manifest;
      const regSummary = res.json.regression_summary;

      setStatusBadge(badge, "paid", "✓ [TERVERIFIKASI · ON-CHAIN]");
      if (empty) empty.hidden = true;
      if (body) body.hidden = false;

      const net = manifest.network || "stellar:testnet";
      const usdc = manifest.amount_usdc || "0.01";
      el("ev-network-amount").textContent = `${net} · ${usdc} USDC`;

      const outcomeA = manifest.order_a_reconcile?.outcome || {};
      const ledgerA = outcomeA.ledger ?? manifest.order_a_reconcile?.latest_ledger ?? "—";
      el("ev-ledger").textContent = String(ledgerA);

      el("ev-elapsed").textContent = formatDuration(manifest.recovery_elapsed_ms);

      const eventsSeen = manifest.order_a_reconcile?.events_seen ?? "—";
      const candTxs = manifest.order_a_reconcile?.unique_candidate_txs ?? "—";
      const pages = manifest.order_a_reconcile?.pages_fetched ?? "—";
      el("ev-scan-stats").textContent = `${candTxs} tx / ${eventsSeen} event (${pages} hal)`;

      const txHash = outcomeA.tx_hash || "";
      el("ev-tx-hash").textContent = txHash || "—";

      const links = safeTxLinks(txHash);
      const expertLink = el("ev-link-expert");
      const labLink = el("ev-link-lab");
      if (links && expertLink && labLink) {
        expertLink.href = links.expert;
        labLink.href = links.lab;
        expertLink.hidden = false;
        labLink.hidden = false;
      } else {
        if (expertLink) expertLink.hidden = true;
        if (labLink) labLink.hidden = true;
      }

      const expA = manifest.order_a_expectation || {};
      const expB = manifest.order_b_negative_control_expectation || {};
      const recB = manifest.order_b_negative_control_reconcile || {};

      el("ev-order-a-summary").textContent =
        `Status: ${outcomeA.status || "matched"} · exact_auth_xdr_match=${String(Boolean(outcomeA.exact_auth_xdr_match))} · fee_bump=${String(Boolean(outcomeA.is_fee_bump))}. Pemulihan menemukan transaksi asli tanpa txHash dari /settle.`;
      el("ev-order-a-meta").textContent =
        `nonce=${expA.nonce ?? "—"} · sha256=${manifest.fee_stats_payload_sha256 || "—"}`;

      const checksB = Array.isArray(recB.candidate_checks) ? recB.candidate_checks : [];
      const matchingTxReject = checksB.find((c) => c && c.tx_hash === txHash);
      const rejectReason =
        matchingTxReject?.reason ||
        `Outcome: ${recB.outcome?.status || "not_found"} (nonce berbeda, tidak dikreditkan)`;

      el("ev-order-b-summary").textContent = `Outcome: ${recB.outcome?.status || "not_found"} — ${rejectReason}`;
      el("ev-order-b-meta").textContent =
        `nonce=${expB.nonce ?? "—"} (berbeda dari A) · auth_fp=${expB.auth_entry_fingerprint || "—"}`;

      renderRegressionSummary(regSummary);
    } catch {
      setStatusBadge(badge, "error", "✕ [KESALAHAN]");
      if (body) body.hidden = true;
      if (empty) empty.hidden = false;
      if (emptyText) {
        emptyText.textContent = "Terjadi kesalahan jaringan saat membaca /api/evidence/manifest.";
      }
    }
  }

  function renderRegressionSummary(summary) {
    const panel = el("ev-regression-panel");
    const caption = el("ev-regression-caption");
    const grid = el("ev-regression-grid");
    if (!panel || !grid) return;

    if (!summary || typeof summary !== "object") {
      panel.hidden = true;
      return;
    }

    panel.hidden = false;
    grid.replaceChildren();

    const entries = Object.entries(summary).filter(
      ([, v]) => typeof v === "string" || typeof v === "number" || typeof v === "boolean",
    );

    if (caption) {
      caption.textContent = "Ringkasan uji regresi otomatis dari evidence/regression_20x.json";
    }

    for (const [key, val] of entries.slice(0, 8)) {
      const tile = document.createElement("div");
      tile.className = "metric-tile";

      const lbl = document.createElement("span");
      lbl.className = "metric-label";
      lbl.textContent = key.replaceAll("_", " ");

      const vNode = document.createElement("span");
      vNode.className = "metric-value mono";
      vNode.textContent = String(val);

      tile.append(lbl, vNode);
      grid.appendChild(tile);
    }
  }

  /* ---------------- RENDER ORDER A & ORDER B ---------------- */
  function resetOrderCardsForNewRun() {
    appState.orderA = null;
    appState.orderB = null;
    appState.receiptA = null;
    appState.receiptB = null;
    appState.recoveryA = null;
    appState.claimBResult = null;
    appState.clientSha256A = null;
    appState.recoveryElapsedMs = null;
    appState.recoveredAtIso = null;

    setStatusBadge(el("order-a-badge"), "loading");
    setVerifyPill(el("order-a-digest-badge"), "loading", "◌ MEMPROSES...");
    el("order-a-digest-note").textContent =
      "Mengirim pembayaran x402 v2 Exact ke seller & menunggu respons awal...";
    el("a-payment-id").textContent = "—";
    el("a-amount").textContent = "0,01 USDC (100.000 stroops)";
    el("a-nonce").textContent = "—";
    el("a-digest-before").textContent = "—";
    el("a-digest-after").textContent = "—";
    el("a-counts").textContent = "compute: — · recovery: —";
    el("a-elapsed").textContent = "0,0 dtk";
    el("a-tx-hash").textContent = "—";
    el("a-ledger").textContent = "—";
    el("a-http-status").textContent = "—";
    el("a-explorer-links").hidden = true;
    el("btn-reclaim-a").disabled = true;
    el("btn-copy-proof").disabled = true;
    el("a-reclaim-feedback").hidden = true;
    el("a-payload-pre").textContent = "// Menunggu pemulihan payload Order A...";
    el("a-payload-details").open = false;

    setStatusBadge(el("order-b-badge"), "loading");
    el("b-payment-id").textContent = "—";
    el("b-amount").textContent = "0,01 USDC (100.000 stroops)";
    el("b-nonce").textContent = "—";
    el("b-nonce-diff-tag").hidden = true;
    el("b-fingerprint").textContent = "—";
    el("b-tx-hash").textContent = "null (tidak pernah dipalsukan)";
    el("b-receipt-status").textContent = "—";
    el("b-claim-status").textContent = "—";
    el("btn-test-b").disabled = true;
    el("b-response-pre").textContent = "// Menunggu Order B terkunci...";
    el("b-response-details").open = false;
  }

  function renderOrderA() {
    const a = appState.orderA || {};
    const rec = appState.receiptA || {};
    const cov = appState.recoveryA || null;

    const paymentId = rec.payment_id || a.payment_id || "—";
    const amountStroops = rec.amount_stroops ?? a.amount_stroops ?? 100000;
    const nonce = rec.auth_nonce ?? a.auth_nonce ?? "—";
    const digestBefore = a.payload_sha256 || rec.payload_sha256 || "—";
    const digestAfter = cov?.payload_sha256 || (a.http_status === 200 ? rec.payload_sha256 || a.payload_sha256 : null);
    const computeCount = cov?.compute_count ?? rec.compute_count ?? a.compute_count ?? "—";
    const recoveryCount = cov?.recovery_count ?? rec.recovery_count ?? a.recovery_count ?? 0;
    const txHash = cov?.settled_tx_hash || rec.settled_tx_hash || a.settled_tx_hash || null;
    const ledger = cov?.settled_ledger ?? rec.settled_ledger ?? a.settled_ledger ?? null;
    const status = cov?.status || rec.status || a.status || "pending";

    el("a-payment-id").textContent = String(paymentId);
    el("a-amount").textContent = formatStroopsUsdc(Number(amountStroops));
    el("a-nonce").textContent = String(nonce);
    el("a-digest-before").textContent = String(digestBefore);
    el("a-digest-after").textContent = digestAfter ? String(digestAfter) : "— (belum pulih)";
    el("a-counts").textContent = `compute: ${computeCount} · recovery: ${recoveryCount}`;

    if (appState.recoveryElapsedMs !== null) {
      el("a-elapsed").textContent = formatDuration(appState.recoveryElapsedMs);
    }

    if (txHash) {
      el("a-tx-hash").textContent = String(txHash);
    } else if (a.http_status === 202 || status === "unknown_do_not_repay") {
      el("a-tx-hash").textContent = "— (belum diterima · balasan /settle putus, 0 txHash)";
    } else {
      el("a-tx-hash").textContent = "—";
    }

    el("a-ledger").textContent = ledger !== null && ledger !== undefined ? String(ledger) : "—";

    const initialHttp = a.http_status ? `HTTP ${a.http_status}` : "—";
    const latestHttp = cov
      ? `Klaim HTTP ${cov.http_status}`
      : status === "paid"
        ? "Receipt PAID"
        : "Menunggu RPC";
    el("a-http-status").textContent = `${initialHttp} → ${latestHttp}`;

    // Badge + Digest Verification Callout
    if (status === "paid" && (cov?.payload || a.http_status === 200)) {
      setStatusBadge(el("order-a-badge"), "paid");
      const hashesMatch =
        Boolean(digestBefore) &&
        Boolean(digestAfter) &&
        digestBefore !== "—" &&
        digestBefore === digestAfter;
      const serverVerified = cov ? cov.digest_verified : true;
      const clientExact =
        appState.clientSha256A &&
        digestBefore &&
        appState.clientSha256A === digestBefore;

      if (hashesMatch && serverVerified) {
        setVerifyPill(
          el("order-a-digest-badge"),
          "paid",
          clientExact
            ? "✓ DIGEST COCOK (BYTE IDENTIK · KLIEN & SERVER)"
            : "✓ DIGEST COCOK (BYTE IDENTIK)",
        );
        el("order-a-digest-note").textContent =
          "Digest SHA-256 sebelum putus (202) persis sama dengan ciphertext yang didekripsi ulang — nol komputasi ulang, nol tagihan ganda.";
      } else {
        setVerifyPill(el("order-a-digest-badge"), "error", "✕ DIGEST TIDAK COCOK");
        el("order-a-digest-note").textContent =
          "Peringatan: SHA-256 sebelum dan sesudah pemulihan berbeda.";
      }
    } else if (status === "unknown_do_not_repay" || status === "pending_settle" || a.http_status === 202) {
      setStatusBadge(el("order-a-badge"), "pending");
      setVerifyPill(el("order-a-digest-badge"), "pending", "⏳ BELUM PULIH (TERTUNDA)");
      el("order-a-digest-note").textContent =
        "Belum diketahui — jangan bayar lagi. Digest SHA-256 sudah dikunci, worker sedang memindai Stellar RPC tanpa txHash.";
    } else if (status === "expired" || status === "failed") {
      setStatusBadge(el("order-a-badge"), "error");
      setVerifyPill(el("order-a-digest-badge"), "error", "✕ GAGAL / KEDALUWARSA");
      el("order-a-digest-note").textContent =
        rec.last_error || "Settlement tidak terkonfirmasi di jaringan sebelum kedaluwarsa.";
    }

    // Explorer links
    const links = safeTxLinks(txHash);
    const linkRow = el("a-explorer-links");
    if (links && linkRow) {
      el("a-link-expert").href = links.expert;
      el("a-link-lab").href = links.lab;
      linkRow.hidden = false;
    } else if (linkRow) {
      linkRow.hidden = true;
    }

    // Buttons enabled once PAID
    const isPaid = status === "paid";
    el("btn-reclaim-a").disabled = !isPaid || !paymentId || paymentId === "—";
    el("btn-copy-proof").disabled = !isPaid;

    // Payload box
    const payloadToShow = cov?.payload ?? a.payload ?? null;
    if (payloadToShow) {
      el("a-payload-pre").textContent = JSON.stringify(payloadToShow, null, 2);
    }
  }

  function renderOrderB() {
    const b = appState.orderB || {};
    const rec = appState.receiptB || {};
    const claim = appState.claimBResult || null;

    const paymentId = rec.payment_id || b.payment_id || "—";
    const amountStroops = rec.amount_stroops ?? b.amount_stroops ?? 100000;
    const nonceB = rec.auth_nonce ?? b.auth_nonce ?? "—";
    const nonceA = appState.receiptA?.auth_nonce ?? appState.orderA?.auth_nonce ?? null;
    const fpB = b.auth_entry_fingerprint || "—";
    const txHashB = rec.settled_tx_hash ?? b.settled_tx_hash ?? null;
    const receiptStatus = rec.status || b.status || "locked";

    el("b-payment-id").textContent = String(paymentId);
    el("b-amount").textContent = formatStroopsUsdc(Number(amountStroops));
    el("b-nonce").textContent = String(nonceB);

    const diffTag = el("b-nonce-diff-tag");
    if (diffTag) {
      const hasBoth = nonceA !== null && nonceB !== "—" && String(nonceA) !== String(nonceB);
      diffTag.hidden = !hasBoth;
    }

    el("b-fingerprint").textContent = String(fpB);
    el("b-tx-hash").textContent = txHashB
      ? String(txHashB)
      : "null (tidak pernah dipalsukan)";
    el("b-receipt-status").textContent = String(receiptStatus);

    el("btn-test-b").disabled = !paymentId || paymentId === "—";

    if (claim) {
      if (claim.http_status === 409) {
        setStatusBadge(el("order-b-badge"), "locked");
        el("b-claim-status").textContent = "HTTP 409 Conflict — Terkunci (Sesuai Ekspektasi)";
        el("order-b-reason").textContent =
          "Nominal & akun identik, tetapi nonce & sidik SorobanAuthorizationEntry berbeda — payload B tetap terkunci (HTTP 409 Conflict).";
      } else {
        setStatusBadge(el("order-b-badge"), "error", `✕ [HTTP ${claim.http_status}]`);
        el("b-claim-status").textContent = `HTTP ${claim.http_status}`;
      }
      el("b-response-pre").textContent = JSON.stringify(
        {
          http_status: claim.http_status,
          response: claim.raw,
        },
        null,
        2,
      );
    } else if (paymentId !== "—") {
      setStatusBadge(el("order-b-badge"), "locked");
      el("b-claim-status").textContent = "Siap diuji (menunggu verifikasi 409)";
    }
  }

  /* ---------------- RECOVERY ACTIONS ---------------- */
  async function recoverOrderA(isManualReclaim) {
    const paymentId = appState.receiptA?.payment_id || appState.orderA?.payment_id;
    if (!paymentId) return false;

    const btn = el("btn-reclaim-a");
    const feedback = el("a-reclaim-feedback");
    if (isManualReclaim && btn) {
      btn.disabled = true;
    }

    try {
      const res = await fetchJson("/api/demo/recover", {
        method: "POST",
        body: JSON.stringify({ payment_id: paymentId }),
      });
      const norm = normalizeRecoverResponse(res.status, res.json);

      if (norm.http_status === 200 && norm.payload) {
        appState.recoveryA = norm;
        appState.recoveredAtIso = new Date().toISOString();
        appState.clientSha256A = await computeClientSha256Hex(norm.payload, norm.payload_raw);

        // Refresh receipt metadata for latest counters
        try {
          const recRes = await fetchJson(`/api/receipts/${encodeURIComponent(paymentId)}`);
          if (recRes.ok && recRes.json) {
            appState.receiptA = recRes.json;
          }
        } catch {
          // Keep existing receipt data
        }

        renderOrderA();

        if (isManualReclaim && feedback) {
          feedback.hidden = false;
          feedback.className = "inline-feedback";
          const cCount = norm.compute_count ?? appState.receiptA?.compute_count ?? 1;
          const rCount = norm.recovery_count ?? appState.receiptA?.recovery_count ?? 1;
          feedback.textContent = `✓ Klaim ulang berhasil via challenge Ed25519 baru — recovery_count=${rCount}, compute_count tetap ${cCount}, 0 transaksi on-chain baru!`;
        }
        return true;
      }

      if (isManualReclaim && feedback) {
        feedback.hidden = false;
        feedback.className = "inline-feedback is-error";
        feedback.textContent = `✕ Klaim ulang gagal (HTTP ${norm.http_status}): ${norm.message || "Coba lagi."}`;
      }
      return false;
    } catch (err) {
      if (isManualReclaim && feedback) {
        feedback.hidden = false;
        feedback.className = "inline-feedback is-error";
        feedback.textContent = `✕ Gagal menghubungi /api/demo/recover: ${err?.message || "kesalahan jaringan"}`;
      }
      return false;
    } finally {
      if (isManualReclaim && btn) {
        btn.disabled = false;
      }
    }
  }

  async function testOrderBLocked(openDetails) {
    const paymentId = appState.receiptB?.payment_id || appState.orderB?.payment_id;
    if (!paymentId) return false;

    const btn = el("btn-test-b");
    if (btn) btn.disabled = true;

    try {
      const res = await fetchJson("/api/demo/recover", {
        method: "POST",
        body: JSON.stringify({ payment_id: paymentId }),
      });
      const norm = normalizeRecoverResponse(res.status, res.json);
      appState.claimBResult = norm;

      try {
        const recRes = await fetchJson(`/api/receipts/${encodeURIComponent(paymentId)}`);
        if (recRes.ok && recRes.json) {
          appState.receiptB = recRes.json;
        }
      } catch {
        // Keep existing receiptB
      }

      renderOrderB();
      if (openDetails) {
        el("b-response-details").open = true;
      }
      return norm.http_status === 409;
    } catch (err) {
      appState.claimBResult = {
        http_status: 0,
        raw: { error: "network_error", message: err?.message || "network error" },
      };
      renderOrderB();
      return false;
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  /* ---------------- POLLING LOOP ---------------- */
  async function pollUntilSettled(myRunSeq) {
    const paymentIdA = appState.orderA?.payment_id;
    const paymentIdB = appState.orderB?.payment_id;
    if (!paymentIdA) return;

    const pollStep = async () => {
      if (appState.runSeq !== myRunSeq) return;

      const elapsedMs = performance.now() - appState.startedAtMs;
      try {
        const fetches = [fetchJson(`/api/receipts/${encodeURIComponent(paymentIdA)}`)];
        if (paymentIdB) {
          fetches.push(fetchJson(`/api/receipts/${encodeURIComponent(paymentIdB)}`));
        }
        const [resA, resB] = await Promise.all(fetches);
        if (appState.runSeq !== myRunSeq) return;

        if (resA?.ok && resA.json) {
          appState.receiptA = resA.json;
        }
        if (resB?.ok && resB.json) {
          appState.receiptB = resB.json;
        }

        renderOrderA();
        renderOrderB();

        const statusA = appState.receiptA?.status;
        if (statusA === "paid") {
          stopPolling();
          appState.recoveryElapsedMs = Math.round(performance.now() - appState.startedAtMs);
          stopElapsedTimer();
          const txt = el("live-elapsed-text");
          if (txt) txt.textContent = formatShortDuration(appState.recoveryElapsedMs);

          setStepState(4, "done", "✓ Ditemukan");
          setStepState(5, "active", "◌ Klaim A & Uji B");
          setBanner(
            "loading",
            "Transaksi ditemukan di Stellar RPC! Memulihkan payload terenkripsi Order A via challenge Ed25519 & memverifikasi Order B tetap terkunci (409)...",
          );

          const recoveredOk = await recoverOrderA(false);
          const bLockedOk = paymentIdB ? await testOrderBLocked(false) : true;

          if (appState.runSeq !== myRunSeq) return;

          if (recoveredOk && bLockedOk) {
            setStepState(5, "done", "✓ A Pulih · B 409");
            setBanner(
              "paid",
              `Pemulihan tuntas dalam ${formatDuration(appState.recoveryElapsedMs)}! Order A pulih byte-identik tanpa bayar ulang; Order B tetap terkunci (HTTP 409).`,
            );
          } else if (recoveredOk) {
            setStepState(5, "done", "✓ Order A Pulih");
            setBanner(
              "paid",
              `Order A pulih dalam ${formatDuration(appState.recoveryElapsedMs)}. Periksa hasil uji Kontrol Negatif B di panel kanan.`,
            );
          } else {
            setStepState(5, "error", "✕ Gagal Klaim");
            setBanner(
              "error",
              "Order A sudah PAID di ledger, tetapi klaim pemulihan gagal. Coba klik Ulangi Klaim A.",
            );
          }

          finishRunUI();
          return;
        }

        if (statusA === "expired" || statusA === "failed") {
          stopPolling();
          stopElapsedTimer();
          setStepState(4, "error", "✕ Kedaluwarsa");
          setBanner(
            "error",
            `Order A berakhir dengan status ${statusA}: ${appState.receiptA?.last_error || "tidak ditemukan di ledger"}.`,
          );
          finishRunUI();
          return;
        }
      } catch {
        // Transient poll error; continue until timeout
      }

      if (elapsedMs >= POLL_TIMEOUT_MS) {
        stopPolling();
        stopElapsedTimer();
        setStepState(4, "error", "✕ Timeout 45d");
        setBanner(
          "error",
          "Batas waktu polling 45 detik tercapai. Pastikan encore-worker berjalan dan Stellar Testnet RPC dapat dijangkau.",
        );
        finishRunUI();
        return;
      }

      appState.pollHandle = window.setTimeout(pollStep, POLL_INTERVAL_MS);
    };

    await pollStep();
  }

  function finishRunUI() {
    appState.running = false;
    const btn = el("primary-run-btn");
    const icon = el("primary-btn-icon");
    if (btn) btn.disabled = false;
    if (icon) icon.textContent = "⚡";
    updatePrimaryButtonLabel();
  }

  /* ---------------- PRIMARY DEMO RUN ---------------- */
  async function runDemo() {
    if (appState.running) return;
    stopPolling();
    stopElapsedTimer();

    appState.running = true;
    appState.runSeq += 1;
    const myRunSeq = appState.runSeq;
    appState.startedAtMs = performance.now();
    appState.startedAtIso = new Date().toISOString();

    const btn = el("primary-run-btn");
    const icon = el("primary-btn-icon");
    const lbl = el("primary-btn-label");
    if (btn) btn.disabled = true;
    if (icon) icon.textContent = "◌";
    if (lbl) lbl.textContent = "Menjalankan pembayaran x402 di Stellar Testnet...";

    resetPipeline();
    resetOrderCardsForNewRun();
    startElapsedTimer();

    setStepState(1, "active", "◌ Negosiasi 402");
    setBanner(
      "loading",
      `Meminta ${appState.endpoint} (mode: ${appState.mode}) — menandatangani otorisasi Soroban USDC 0,01 & mengunci Order A + Kontrol Negatif B...`,
    );

    try {
      const res = await fetchJson("/api/demo/run", {
        method: "POST",
        body: JSON.stringify({
          endpoint: appState.endpoint,
          mode: appState.mode,
        }),
      });

      if (appState.runSeq !== myRunSeq) return;

      if (!res.ok || !res.json) {
        stopElapsedTimer();
        const errCode = res.json?.error || `HTTP ${res.status}`;
        const errMsg =
          res.json?.message ||
          (res.status === 503
            ? "DEMO_BUYER_URL belum dikonfigurasi pada encore-seller."
            : "Permintaan ke demo buyer gagal.");
        setStepState(1, "error", "✕ Gagal");
        setStatusBadge(el("order-a-badge"), "error");
        setStatusBadge(el("order-b-badge"), "error");
        setBanner("error", `Gagal memulai demo (${errCode}): ${errMsg}`);
        finishRunUI();
        return;
      }

      const data = res.json;
      appState.orderA = normalizeOrder(data.order_a, data);
      appState.orderB = normalizeOrder(data.order_b, data);

      if (!appState.orderA || !appState.orderA.payment_id) {
        stopElapsedTimer();
        setStepState(1, "error", "✕ Respons Invalid");
        setBanner("error", "Respons /api/demo/run tidak menyertakan order_a.payment_id.");
        finishRunUI();
        return;
      }

      setStepState(1, "done", "✓ 402 Valid");
      setStepState(2, "done", "✓ Terenkripsi");

      // Normal 200 OK path
      if (appState.mode === "normal" && appState.orderA.http_status === 200) {
        appState.recoveryElapsedMs = Math.round(performance.now() - appState.startedAtMs);
        stopElapsedTimer();
        const txt = el("live-elapsed-text");
        if (txt) txt.textContent = formatShortDuration(appState.recoveryElapsedMs);

        setStepState(3, "skipped", "— 200 Langsung");
        setStepState(4, "skipped", "— Tidak Perlu");
        setStepState(5, "active", "◌ Verifikasi");

        if (appState.orderA.payload) {
          appState.clientSha256A = await computeClientSha256Hex(appState.orderA.payload, null);
        }

        // Fetch canonical receipt metadata for Order A & Order B
        try {
          const recA = await fetchJson(
            `/api/receipts/${encodeURIComponent(appState.orderA.payment_id)}`,
          );
          if (recA.ok && recA.json) appState.receiptA = recA.json;
        } catch {
          // ignore
        }

        if (appState.orderB?.payment_id) {
          try {
            const recB = await fetchJson(
              `/api/receipts/${encodeURIComponent(appState.orderB.payment_id)}`,
            );
            if (recB.ok && recB.json) appState.receiptB = recB.json;
          } catch {
            // ignore
          }
          await testOrderBLocked(false);
        }

        renderOrderA();
        renderOrderB();
        setStepState(5, "done", "✓ 200 OK");
        setBanner(
          "paid",
          `Mode Normal selesai (HTTP 200 OK dalam ${formatDuration(appState.recoveryElapsedMs)}). Anda tetap dapat menguji Ulangi Klaim A (0 transaksi baru) dan Kontrol Negatif B.`,
        );
        finishRunUI();
        return;
      }

      // Drop-reply 202 Accepted path (zero txHash!) — or transport error carrying Order A payment_id
      const statusA = Number(appState.orderA?.http_status ?? 0);
      const isUncertainDrop =
        statusA === 202 ||
        (statusA === 502 && appState.orderA?.status === "unknown_do_not_repay");

      if (!isUncertainDrop) {
        stopElapsedTimer();
        setStepState(3, "error", `✕ HTTP ${statusA || "ERR"}`);
        renderOrderA();
        renderOrderB();
        setStatusBadge(el("order-a-badge"), "error");
        const reason =
          appState.orderA?.raw?.message ||
          appState.orderA?.raw?.error ||
          `Respons Order A tidak terduga (HTTP ${statusA || "?"})`;
        setBanner("error", `Gagal memproses Order A: ${reason}`);
        finishRunUI();
        return;
      }

      setStepState(3, "warning", statusA === 202 ? "⏳ 202 Putus" : "⏳ Putus (502)");
      setStepState(4, "active", "◌ Scan RPC");

      renderOrderA();
      renderOrderB();

      setBanner(
        "pending",
        "Belum diketahui — jangan bayar lagi. Balasan /settle diputus (0 txHash). Memindai Stellar Testnet RPC via sidik XDR SorobanAuthorizationEntry + nonce...",
      );

      await pollUntilSettled(myRunSeq);
    } catch (err) {
      if (appState.runSeq !== myRunSeq) return;
      stopElapsedTimer();
      setStepState(1, "error", "✕ Error");
      setStatusBadge(el("order-a-badge"), "error");
      setBanner(
        "error",
        `Kesalahan jaringan saat menjalankan demo: ${err?.message || "tidak dapat terhubung"}`,
      );
      finishRunUI();
    }
  }

  /* ---------------- COPY PROOF JSON ---------------- */
  async function copyProofJson() {
    const a = appState.orderA || {};
    const recA = appState.receiptA || {};
    const covA = appState.recoveryA || {};
    const b = appState.orderB || {};
    const recB = appState.receiptB || {};
    const txHash = covA.settled_tx_hash || recA.settled_tx_hash || a.settled_tx_hash || null;

    const proof = {
      schema: "encore402.live_demo_proof.v1",
      captured_at: new Date().toISOString(),
      started_at: appState.startedAtIso,
      recovered_at: appState.recoveredAtIso,
      endpoint: appState.endpoint,
      mode: appState.mode,
      network: recA.network || "stellar:testnet",
      recovery_elapsed_ms: appState.recoveryElapsedMs,
      order_a: {
        payment_id: recA.payment_id || a.payment_id || null,
        status: covA.status || recA.status || a.status || null,
        payer: recA.payer || a.payer || null,
        recipient: recA.recipient || a.recipient || null,
        amount_stroops: recA.amount_stroops ?? a.amount_stroops ?? 100000,
        auth_nonce: recA.auth_nonce ?? a.auth_nonce ?? null,
        digest_before_202: a.payload_sha256 || recA.payload_sha256 || null,
        digest_after_recovery: covA.payload_sha256 || recA.payload_sha256 || null,
        client_computed_sha256: appState.clientSha256A,
        digest_verified: Boolean(
          covA.digest_verified === true ||
            (appState.mode === "normal" &&
              Boolean(appState.clientSha256A) &&
              Boolean(a.payload_sha256) &&
              appState.clientSha256A === a.payload_sha256),
        ),
        compute_count: covA.compute_count ?? recA.compute_count ?? 1,
        recovery_count: covA.recovery_count ?? recA.recovery_count ?? 0,
        settled_tx_hash: txHash,
        settled_ledger: covA.settled_ledger ?? recA.settled_ledger ?? null,
        explorer_links: safeTxLinks(txHash),
      },
      order_b_negative_control: {
        payment_id: recB.payment_id || b.payment_id || null,
        status: recB.status || b.status || null,
        payer: recB.payer || b.payer || null,
        recipient: recB.recipient || b.recipient || null,
        amount_stroops: recB.amount_stroops ?? b.amount_stroops ?? 100000,
        auth_nonce: recB.auth_nonce ?? b.auth_nonce ?? null,
        auth_entry_fingerprint: b.auth_entry_fingerprint || null,
        settled_tx_hash: recB.settled_tx_hash ?? null,
        claim_test_http_status: appState.claimBResult?.http_status ?? null,
        claim_test_response: appState.claimBResult?.raw ?? null,
      },
    };

    const jsonText = JSON.stringify(proof, null, 2);
    const label = el("btn-copy-label");

    let copied = false;
    if (navigator.clipboard && navigator.clipboard.writeText) {
      try {
        await navigator.clipboard.writeText(jsonText);
        copied = true;
      } catch {
        copied = false;
      }
    }

    if (!copied) {
      const ta = document.createElement("textarea");
      ta.value = jsonText;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      try {
        copied = document.execCommand("copy");
      } catch {
        copied = false;
      }
      document.body.removeChild(ta);
    }

    if (label) {
      label.textContent = copied ? "✓ Bukti JSON Tersalin!" : "Gagal Menyalin";
      window.setTimeout(() => {
        label.textContent = "Salin Bukti (JSON)";
      }, 2200);
    }
  }

  /* ---------------- WIRE CONTROLS ---------------- */
  function bindEvents() {
    document.querySelectorAll("[data-endpoint]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (appState.isRunning) return;
        const val = btn.getAttribute("data-endpoint");
        if (!val) return;
        appState.endpoint = val;
        document.querySelectorAll("[data-endpoint]").forEach((other) => {
          const active = other === btn;
          other.classList.toggle("is-active", active);
          other.setAttribute("aria-checked", String(active));
        });
        updatePrimaryButtonLabel();
      });
    });

    document.querySelectorAll("[data-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (appState.isRunning) return;
        const val = btn.getAttribute("data-mode");
        if (!val) return;
        appState.mode = val;
        document.querySelectorAll("[data-mode]").forEach((other) => {
          const active = other === btn;
          other.classList.toggle("is-active", active);
          other.setAttribute("aria-checked", String(active));
        });
        updatePrimaryButtonLabel();
      });
    });

    const runBtn = el("primary-run-btn");
    if (runBtn) {
      runBtn.addEventListener("click", () => {
        void runDemo();
      });
    }

    const reclaimBtn = el("btn-reclaim-a");
    if (reclaimBtn) {
      reclaimBtn.addEventListener("click", () => {
        void recoverOrderA(true);
      });
    }

    const copyBtn = el("btn-copy-proof");
    if (copyBtn) {
      copyBtn.addEventListener("click", () => {
        void copyProofJson();
      });
    }

    const testBBtn = el("btn-test-b");
    if (testBBtn) {
      testBBtn.addEventListener("click", () => {
        void testOrderBLocked(true);
      });
    }
  }

  document.addEventListener("DOMContentLoaded", () => {
    bindEvents();
    updatePrimaryButtonLabel();
    void loadWalletStatus();
    void loadEvidenceManifest();
  });
})();
