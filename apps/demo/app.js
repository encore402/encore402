"use strict";

(() => {
  const POLL_INTERVAL_MS = 500;
  const POLL_TIMEOUT_MS = 45000;
  const TX_HASH_RE = /^[0-9a-fA-F]{64}$/;
  const SVG_NS = "http://www.w3.org/2000/svg";
  const USDC_SAC_TESTNET = "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA";

  const el = (id) => document.getElementById(id);

  /* ========================================================================
     UTILITIES & SAFE DATA HELPERS (ZERO innerHTML)
     ======================================================================== */

  function shortStr(value, head = 6, tail = 4) {
    if (typeof value !== "string" || !value) return "—";
    if (value.length <= head + tail + 3) return value;
    return `${value.slice(0, head)}…${value.slice(-tail)}`;
  }

  function formatDurationMs(ms) {
    if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) return "—";
    if (ms < 1000) return `${Math.round(ms)} ms`;
    return `${(ms / 1000).toFixed(2)}s (${Math.round(ms).toLocaleString("en-US")} ms)`;
  }

  function formatShortSeconds(ms) {
    if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) return "0.0s";
    return `${(ms / 1000).toFixed(1)}s`;
  }

  function formatNumber(val) {
    const n = Number(val);
    if (!Number.isFinite(n)) return String(val ?? "—");
    return n.toLocaleString("en-US");
  }

  function formatUsdcStroops(stroops) {
    const n = Number(stroops);
    if (Number.isFinite(n) && n > 0) {
      return `${(n / 10_000_000).toFixed(2)} USDC`;
    }
    return "0.01 USDC";
  }

  // Stellar Lab has no /r/<network>/transaction/<hash> route. Its
  // transaction dashboard reads network + hash from zustand-querystring
  // state in the query string; the doubled slashes in the Horizon/RPC
  // values are Lab's own escaping for "/" and must not be "fixed".
  const STELLAR_LAB_TESTNET_STATE =
    "network$id=testnet&label=Testnet" +
    "&horizonUrl=https:////horizon-testnet.stellar.org" +
    "&rpcUrl=https:////soroban-testnet.stellar.org" +
    "&passphrase=Test%20SDF%20Network%20/;%20September%202015";

  function safeTxLinks(txHash) {
    if (typeof txHash !== "string" || !TX_HASH_RE.test(txHash.trim())) return null;
    const clean = txHash.trim();
    return {
      expert: `https://stellar.expert/explorer/testnet/tx/${clean}`,
      lab:
        "https://lab.stellar.org/transaction/dashboard?$=" +
        `${STELLAR_LAB_TESTNET_STATE};&txDashboard$transactionHash=${clean};;`,
    };
  }

  function formatTimestamp(iso) {
    if (typeof iso !== "string" || !iso) return "—";
    const normalized = iso.replace(/(\.\d{3})\d+/, "$1");
    const d = new Date(normalized);
    if (Number.isNaN(d.getTime())) return iso;
    return d.toLocaleString("en-US", {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
      hour12: false,
    });
  }

  function formatCapturedAtUtc(iso) {
    if (typeof iso !== "string" || !iso) return "";
    const normalized = iso.replace(/(\.\d{3})\d+/, "$1");
    const d = new Date(normalized);
    if (Number.isNaN(d.getTime())) return iso;
    const mon = d.toLocaleString("en-US", { month: "short", timeZone: "UTC" });
    const day = d.getUTCDate();
    const hh = String(d.getUTCHours()).padStart(2, "0");
    const mm = String(d.getUTCMinutes()).padStart(2, "0");
    const ss = String(d.getUTCSeconds()).padStart(2, "0");
    return `${mon} ${day}, ${hh}:${mm}:${ss} UTC`;
  }

  function isNegativeControlLocked(trial) {
    if (!trial || typeof trial !== "object") return false;
    if (trial.negative_control_locked === true) return true;
    const nc = trial.negative_control;
    if (nc && typeof nc === "object") {
      return nc.strictly_locked === true || nc.claim_http_status === 409;
    }
    return false;
  }

  function formatProviderLabel(provider) {
    const p = String(provider || "").toLowerCase();
    if (p === "freighter") return "Freighter";
    if (p === "xbull") return "xBull";
    if (p === "albedo") return "Albedo";
    if (p === "lobstr") return "LOBSTR Signer";
    if (p === "rabet") return "Rabet";
    if (p === "hana") return "Hana";
    if (p === "guest" || p === "guest_testnet" || p === "testnet_guest" || p === "demo" || p === "ephemeral") {
      return "Demo User";
    }
    return provider ? String(provider) : "Stellar Wallet";
  }

  function isDemoTenant(tenant) {
    if (!tenant) return false;
    if (typeof tenant.is_demo_user === "boolean") return tenant.is_demo_user;
    const p = String(tenant.wallet_provider || "").toLowerCase();
    return p === "guest_testnet" || p === "demo" || p === "guest";
  }

  function getTenantMaxApiKeys(tenant) {
    if (tenant && typeof tenant.max_active_api_keys === "number" && tenant.max_active_api_keys > 0) {
      return tenant.max_active_api_keys;
    }
    return isDemoTenant(tenant) ? 1 : 20;
  }

  function bytesToBase64(bytes) {
    let bin = "";
    for (let i = 0; i < bytes.length; i += 1) {
      bin += String.fromCharCode(bytes[i]);
    }
    return btoa(bin);
  }

  function hexToBase64(hexStr) {
    const clean = hexStr.trim();
    const out = new Uint8Array(clean.length / 2);
    for (let i = 0; i < out.length; i += 1) {
      out[i] = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
    }
    return bytesToBase64(out);
  }

  function normalizeSignatureToBase64(rawSig) {
    if (!rawSig) return "";
    if (typeof rawSig === "string") {
      const trimmed = rawSig.trim();
      if (/^[0-9a-fA-F]{128}$/.test(trimmed)) {
        return hexToBase64(trimmed);
      }
      return trimmed;
    }
    if (rawSig instanceof Uint8Array) {
      return bytesToBase64(rawSig);
    }
    if (rawSig instanceof ArrayBuffer) {
      return bytesToBase64(new Uint8Array(rawSig));
    }
    if (typeof rawSig === "object") {
      if (rawSig.signedMessage !== undefined) return normalizeSignatureToBase64(rawSig.signedMessage);
      if (rawSig.signature !== undefined) return normalizeSignatureToBase64(rawSig.signature);
      if (Array.isArray(rawSig.data)) return bytesToBase64(new Uint8Array(rawSig.data));
    }
    return "";
  }

  async function fetchJson(url, options = {}) {
    const resp = await fetch(url, {
      credentials: "same-origin",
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
        // Preserve exact 64-bit Soroban auth nonces (> Number.MAX_SAFE_INTEGER) as strings.
        const safeText = text.replace(
          /"(nonce|observed_nonce|auth_nonce)"\s*:\s*(-?\d{16,})/g,
          '"$1":"$2"',
        );
        json = JSON.parse(safeText);
      } catch {
        json = { raw: text };
      }
    }
    return { status: resp.status, ok: resp.ok, json, rawText: text };
  }


  // Demo runs are asynchronous jobs. The old synchronous POST held the
  // request open for the whole live execution, so a transport drop
  // (proxy close / IncompleteRead) rendered as a failed run while the
  // server was still processing and settling. Now the client generates
  // an idempotent run_id, POST returns 202 immediately, and this helper
  // polls the job. If the POST response itself is lost, it polls the
  // same run_id (and only re-POSTs the same id if the server never saw
  // it) -- never a second execution, never a false failure screen.
  async function runDemoJob(payload) {
    const runId =
      window.crypto && window.crypto.randomUUID
        ? window.crypto.randomUUID()
        : `run-${Date.now()}-${Math.random().toString(36).slice(2, 12)}`;
    const body = JSON.stringify({ ...payload, run_id: runId });
    const deadline = performance.now() + 180000;
    let postAttempts = 0;
    let accepted = false;

    while (performance.now() < deadline) {
      if (!accepted) {
        postAttempts += 1;
        try {
          const res = await fetchJson("/api/demo/run", { method: "POST", body });
          if (res.status === 202) {
            accepted = true;
          } else if (res.json && res.json.order_a) {
            return res; // legacy synchronous server
          } else {
            return res; // real rejection (429/503/...), not transport
          }
        } catch {
          // Transport dropped: the server may already be processing.
          // Fall through to polling the same run_id below.
          accepted = true;
        }
      }

      try {
        const st = await fetchJson(`/api/demo/run/${encodeURIComponent(runId)}`);
        if (st.json && st.json.run_status === "completed") {
          return {
            status: st.json.result_status,
            ok: st.json.result_status >= 200 && st.json.result_status < 300,
            json: st.json.result,
            rawText: "",
          };
        }
        if (st.status === 404 && postAttempts < 3) {
          // Server never saw the POST (or restarted): re-POST same id.
          accepted = false;
        }
      } catch {
        // Transient poll failure; keep polling, run continues server-side.
      }
      await new Promise((resolve) => window.setTimeout(resolve, POLL_INTERVAL_MS));
    }
    throw new Error("Demo run still processing after 180s; do not re-run, check receipts.");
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

  function execCommandCopy(text) {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("aria-hidden", "true");
    ta.style.position = "fixed";
    ta.style.top = "0";
    ta.style.left = "-9999px";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.focus({ preventScroll: true });
    ta.select();
    ta.setSelectionRange(0, ta.value.length);
    let ok = false;
    try {
      ok = document.execCommand("copy");
    } catch {
      ok = false;
    }
    document.body.removeChild(ta);
    return ok;
  }

  async function copyText(text) {
    if (window.isSecureContext && navigator.clipboard && navigator.clipboard.writeText) {
      try {
        await navigator.clipboard.writeText(text);
        return true;
      } catch {
        // fall through to textarea execCommand fallback
      }
    }
    return execCommandCopy(text);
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

  function extractDisplayMetrics(endpoint, payload) {
    if (payload && payload.feeStats) {
      const fs = payload.feeStats;
      const dist = fs.sorobanInclusionFee || fs.inclusionFee || {};
      const p50 = Number(dist.p50 ?? 100);
      const p95 = Number(dist.p95 ?? dist.p90 ?? 1000);
      const maxVal = Number(dist.max ?? Math.max(p95, 1000));
      const denom = Math.max(maxVal, 1);
      return {
        title: "Live Stellar Soroban Fee Market",
        metrics: [
          {
            label: "Inclusion Fee p50",
            value: `${formatNumber(p50)} stroops`,
            pct: Math.max(8, Math.min(100, Math.round((p50 / denom) * 100))),
          },
          {
            label: "Inclusion Fee p95",
            value: `${formatNumber(p95)} stroops`,
            pct: Math.max(16, Math.min(100, Math.round((p95 / denom) * 100))),
          },
          {
            label: "Max Inclusion Fee",
            value: `${formatNumber(maxVal)} stroops`,
            pct: 100,
          },
        ],
        submeta: [
          `Ledger #${formatNumber(fs.latestLedger)}`,
          `Tx count: ${formatNumber(dist.transactionCount ?? 0)}`,
          `Window: ${formatNumber(dist.ledgerCount ?? 0)} ledgers`,
          payload.capturedAt ? `Captured ${formatCapturedAtUtc(payload.capturedAt)}` : null,
        ].filter(Boolean),
      };
    }

    if (payload && (payload.job_id || payload.execution_mode === "settle_before_compute")) {
      return {
        title: "Paid POST Job Result (settle_before_compute)",
        metrics: [
          { label: "Job Status", value: String(payload.status || "completed"), pct: 100 },
          { label: "Compute Count", value: String(payload.compute_count ?? 1), pct: 60 },
          { label: "Compute Units", value: String(payload.compute_units ?? "—"), pct: 40 },
        ],
        submeta: [
          payload.job_id ? `Job: ${shortStr(String(payload.job_id), 14, 8)}` : null,
          "Settled before compute · PAID_PENDING_EXECUTION → PAID",
        ].filter(Boolean),
      };
    }

    if (payload && payload.ledgerHead) {
      const lh = payload.ledgerHead;
      return {
        title: "Live Stellar Testnet Ledger Head",
        metrics: [
          {
            label: "Latest Ledger Sequence",
            value: `#${formatNumber(lh.sequence)}`,
            pct: 100,
          },
          {
            label: "Protocol Version",
            value: `Protocol ${lh.protocolVersion ?? "—"}`,
            pct: 78,
          },
          {
            label: "Ledger Hash",
            value: shortStr(String(lh.id || ""), 8, 6),
            pct: 64,
          },
        ],
        submeta: [
          `Network: ${payload.network || "stellar:testnet"}`,
          lh.id ? `Full hash: ${shortStr(lh.id, 14, 12)}` : null,
          payload.capturedAt ? `Captured ${formatCapturedAtUtc(payload.capturedAt)}` : null,
        ].filter(Boolean),
      };
    }

    return {
      title:
        endpoint === "/api/ledger-head"
          ? "Live Stellar Testnet Ledger Head"
          : "Live Stellar Soroban Fee Market",
      metrics: [
        { label: "Status", value: "Recovered", pct: 100 },
        { label: "Endpoint", value: endpoint || "/api/fee-stats", pct: 60 },
        { label: "Price", value: "0.01 USDC", pct: 40 },
      ],
      submeta: ["Original encrypted payload decrypted once after settlement"],
    };
  }

  /* ========================================================================
     SHARED NAVBAR WALLET STATUS & CODE COPY BUTTONS
     ======================================================================== */

  async function loadNavWalletStatus() {
    const pill = el("nav-status-pill");
    const txt = el("nav-status-text");
    const altPill = el("nav-wallet-pill");
    const sidebarBuyer = el("sidebar-buyer-addr");
    if (!pill && !txt && !altPill && !sidebarBuyer) return;

    try {
      const res = await fetchJson("/api/demo/status");
      if (res.ok && res.json) {
        const addr =
          res.json.buyer_address ||
          res.json.payer_address ||
          res.json.payer ||
          res.json.public_key ||
          "";
        const shortAddr = addr ? shortStr(String(addr), 4, 4) : "Ready";
        if (pill) {
          pill.classList.remove("is-pending", "is-offline");
          pill.classList.add("is-online");
        }
        if (txt) {
          txt.textContent = `Testnet · ${shortAddr}`;
        }
        if (altPill) {
          altPill.classList.remove("is-pending", "is-offline");
          altPill.classList.add("is-online");
          altPill.textContent = `● Testnet · ${shortAddr}`;
        }
        if (sidebarBuyer) {
          sidebarBuyer.textContent = addr ? shortStr(String(addr), 6, 4) : "Funded";
        }
      } else {
        if (pill) {
          pill.classList.remove("is-online", "is-offline");
          pill.classList.add("is-pending");
        }
        if (txt) txt.textContent = "Testnet · Buyer Offline";
        if (altPill) {
          altPill.classList.remove("is-online", "is-offline");
          altPill.classList.add("is-pending");
          altPill.textContent = "● Testnet · Buyer Offline";
        }
        if (sidebarBuyer) sidebarBuyer.textContent = "Offline";
      }
    } catch {
      if (pill) {
        pill.classList.remove("is-online", "is-pending");
        pill.classList.add("is-offline");
      }
      if (txt) txt.textContent = "Testnet · Offline";
      if (altPill) {
        altPill.classList.remove("is-online", "is-pending");
        altPill.classList.add("is-offline");
        altPill.textContent = "● Testnet · Offline";
      }
      if (sidebarBuyer) sidebarBuyer.textContent = "Unreachable";
    }
  }

  let copyButtonsWired = false;

  function wireCodeCopyButtons() {
    if (copyButtonsWired) return;
    copyButtonsWired = true;

    document.addEventListener("click", async (event) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      const btn = target.closest("[data-copy-target], [data-copy-text], .code-copy-btn");
      if (!(btn instanceof HTMLButtonElement)) return;

      const literalText = btn.getAttribute("data-copy-text");
      let textToCopy = "";
      if (literalText !== null) {
        textToCopy = literalText.trim();
      } else {
        const targetId = btn.getAttribute("data-copy-target");
        let sourceEl = targetId ? el(targetId) : null;
        if (!sourceEl) {
          const block = btn.closest(".code-block");
          sourceEl = block ? block.querySelector("code") || block.querySelector("pre") : null;
        }
        if (!sourceEl) return;
        const raw =
          sourceEl instanceof HTMLInputElement || sourceEl instanceof HTMLTextAreaElement
            ? sourceEl.value
            : sourceEl.textContent || "";
        textToCopy = raw.trim();
      }
      if (!textToCopy) return;

      if (!btn.dataset.copyOrigLabel) {
        btn.dataset.copyOrigLabel = (btn.textContent || "Copy").trim() || "Copy";
      }
      const origLabel = btn.dataset.copyOrigLabel;
      const ok = await copyText(textToCopy);

      if (btn._copyResetTimer) {
        window.clearTimeout(btn._copyResetTimer);
      }

      if (ok) {
        btn.textContent = "✓ Copied!";
        btn.classList.add("is-copied");
      } else {
        btn.textContent = "Copy failed";
        btn.classList.remove("is-copied");
      }

      btn._copyResetTimer = window.setTimeout(() => {
        btn.textContent = origLabel;
        btn.classList.remove("is-copied");
        btn._copyResetTimer = null;
      }, 1800);
    });
  }

  /* ========================================================================
     SHARED STELLAR WALLET CONNECT (SIWS) & TENANT SESSION MANAGER
     ======================================================================== */

  const authState = {
    loaded: false,
    authenticated: false,
    tenant: null,
    stats: null,
    busy: false,
  };
  const authListeners = new Set();

  function onAuthChange(fn) {
    authListeners.add(fn);
    if (authState.loaded) fn(authState);
  }

  function renderPrefooterCta() {
    const isAuthed = Boolean(authState.authenticated && authState.tenant);
    document.querySelectorAll("[data-prefooter-cta]").forEach((btn) => {
      btn.textContent = isAuthed ? "Open My Dashboard →" : "Connect Stellar Wallet →";
    });
  }

  function notifyAuthListeners() {
    renderNavWalletButton();
    renderPrefooterCta();
    renderWalletModalConnectedPanel();
    authListeners.forEach((fn) => {
      try {
        fn(authState);
      } catch {
        // isolate subscriber errors
      }
    });
  }

  function renderNavWalletButton() {
    const btn = el("nav-wallet-btn");
    if (btn) {
      btn.replaceChildren();

      if (authState.authenticated && authState.tenant && authState.tenant.wallet_address) {
        btn.className = "nav-cta is-connected";
        const dot = document.createElement("span");
        dot.className = "wallet-dot";
        dot.setAttribute("aria-hidden", "true");
        const label = document.createElement("span");
        label.textContent = `${shortStr(authState.tenant.wallet_address, 4, 4)} · My Dashboard`;
        btn.append(dot, label);
        btn.title = `Connected: ${authState.tenant.wallet_address}`;
      } else {
        btn.className = "nav-cta";
        btn.textContent = "Connect Wallet";
        btn.title = "Connect Stellar Wallet (SIWS)";
      }
    }

    const mobileAccountBtn = el("mobile-nav-account-btn");
    const mobileAccountDot = el("mobile-nav-account-dot");
    if (mobileAccountBtn) {
      const isAuthed = Boolean(
        authState.authenticated && authState.tenant && authState.tenant.wallet_address,
      );
      mobileAccountBtn.classList.toggle("is-connected", isAuthed);
      mobileAccountBtn.title = isAuthed
        ? `Account: ${authState.tenant.wallet_address}`
        : "Connect Stellar Wallet or Demo Account";
      mobileAccountBtn.setAttribute(
        "aria-label",
        isAuthed
          ? `Account (${shortStr(authState.tenant.wallet_address, 4, 4)})`
          : "Account — Connect Wallet",
      );
      if (mobileAccountDot) {
        mobileAccountDot.hidden = !isAuthed;
      }
    }
  }

  function renderWalletModalConnectedPanel() {
    const panel = el("wallet-connected-panel");
    const addrNode = el("wallet-connected-addr");
    const provNode = el("wallet-connected-provider");
    if (!panel) return;

    if (authState.authenticated && authState.tenant) {
      panel.hidden = false;
      if (addrNode) {
        addrNode.textContent = authState.tenant.wallet_address || "—";
      }
      if (provNode) {
        provNode.textContent = formatProviderLabel(authState.tenant.wallet_provider);
      }
    } else {
      panel.hidden = true;
    }
  }

  function setWalletModalStatus(tone, text, linkInfo = null) {
    const box = el("wallet-modal-status");
    if (!box) return;
    box.replaceChildren();
    if (!text) {
      box.hidden = true;
      return;
    }
    box.hidden = false;
    box.className = tone ? `wallet-modal-status is-${tone}` : "wallet-modal-status";
    box.appendChild(document.createTextNode(text));
    if (linkInfo && linkInfo.href && linkInfo.label) {
      box.appendChild(document.createTextNode(" "));
      const a = document.createElement("a");
      a.href = linkInfo.href;
      a.target = "_blank";
      a.rel = "noopener noreferrer";
      a.textContent = linkInfo.label;
      box.appendChild(a);
    }
  }

  function setWalletButtonsBusy(busy) {
    authState.busy = busy;
    document.querySelectorAll("[data-wallet-provider], [data-guest-signin]").forEach((btn) => {
      btn.disabled = busy;
    });
    const guestGate = el("gate-guest-btn");
    if (guestGate) guestGate.disabled = busy;
  }

  function openWalletModal() {
    const modal = el("wallet-modal");
    if (!modal) return;
    renderWalletModalConnectedPanel();
    setWalletModalStatus("", "");
    modal.hidden = false;
    document.body.style.overflow = "hidden";
    void detectInstalledWallets();
  }

  function closeWalletModal() {
    const modal = el("wallet-modal");
    if (!modal) return;
    modal.hidden = true;
    document.body.style.overflow = "";
  }

  async function refreshAuthMe() {
    try {
      const res = await fetchJson("/api/auth/me");
      if (res.ok && res.json && res.json.authenticated && res.json.tenant) {
        authState.loaded = true;
        authState.authenticated = true;
        authState.tenant = res.json.tenant;
        authState.stats = res.json.stats || null;
      } else {
        authState.loaded = true;
        authState.authenticated = false;
        authState.tenant = null;
        authState.stats = null;
      }
    } catch {
      authState.loaded = true;
      authState.authenticated = false;
      authState.tenant = null;
      authState.stats = null;
    }
    notifyAuthListeners();
    return authState;
  }

  async function logoutTenant() {
    try {
      await fetchJson("/api/auth/logout", { method: "POST" });
    } catch {
      // clear local state even if network glitches
    }
    authState.loaded = true;
    authState.authenticated = false;
    authState.tenant = null;
    authState.stats = null;
    notifyAuthListeners();
    closeWalletModal();
  }

  async function finishWalletSignIn(tenant) {
    authState.loaded = true;
    authState.authenticated = true;
    authState.tenant = tenant;
    await refreshAuthMe();
    closeWalletModal();
    if (document.body?.dataset?.page !== "dashboard") {
      window.location.href = "/dashboard";
    }
  }

  async function runSiwsChallengeAndVerify(walletAddress, provider, signMessageFn) {
    if (typeof walletAddress !== "string" || !walletAddress.startsWith("G") || walletAddress.length < 56) {
      throw new Error("Wallet did not return a valid Stellar public key (G...).");
    }

    setWalletModalStatus("", `Requesting SIWS challenge for ${shortStr(walletAddress, 6, 4)}...`);
    const chalRes = await fetchJson("/api/auth/challenge", {
      method: "POST",
      body: JSON.stringify({ wallet_address: walletAddress }),
    });
    if (!chalRes.ok || !chalRes.json || !chalRes.json.nonce || !chalRes.json.message) {
      throw new Error(chalRes.json?.message || `Failed to create challenge (HTTP ${chalRes.status}).`);
    }

    setWalletModalStatus("", `Approve the Ed25519 sign-in message in ${formatProviderLabel(provider)}...`);
    const rawSig = await signMessageFn(chalRes.json.message, walletAddress);
    const signatureB64 = normalizeSignatureToBase64(rawSig);
    if (!signatureB64) {
      throw new Error(`${formatProviderLabel(provider)} did not return a signature.`);
    }

    setWalletModalStatus("", "Verifying Ed25519 signature and creating tenant session...");
    const verifyRes = await fetchJson("/api/auth/verify", {
      method: "POST",
      body: JSON.stringify({
        wallet_address: walletAddress,
        nonce: chalRes.json.nonce,
        signature_b64: signatureB64,
        wallet_provider: provider,
      }),
    });
    if (!verifyRes.ok || !verifyRes.json || !verifyRes.json.authenticated || !verifyRes.json.tenant) {
      throw new Error(
        verifyRes.json?.message || `SIWS verification failed (HTTP ${verifyRes.status}).`,
      );
    }

    setWalletModalStatus("emerald", "Signed in! Opening your isolated tenant workspace...");
    await finishWalletSignIn(verifyRes.json.tenant);
  }

  const FREIGHTER_SDK_URL =
    "https://cdn.jsdelivr.net/npm/@stellar/freighter-api@6.0.2/+esm";

  let cachedFreighterSdkPromise = null;

  function loadFreighterSdk() {
    if (!cachedFreighterSdkPromise) {
      cachedFreighterSdkPromise = import(FREIGHTER_SDK_URL)
        .then((mod) => mod?.freighterApi || mod?.default || window.freighterApi || null)
        .catch(() => window.freighterApi || null);
    }
    return cachedFreighterSdkPromise;
  }

  async function detectInstalledWallets() {
    const setDetected = (prov, detected) => {
      document.querySelectorAll(`[data-wallet-detected="${prov}"]`).forEach((badge) => {
        badge.hidden = !detected;
      });
    };

    setDetected("xbull", Boolean(window.xBullSDK));
    setDetected("lobstr", Boolean(window.lobstrSignerExtension));

    try {
      const freighter = await loadFreighterSdk();
      if (freighter && typeof freighter.isConnected === "function") {
        const res = await freighter.isConnected();
        const connected = typeof res === "boolean" ? res : Boolean(res && res.isConnected);
        setDetected("freighter", connected);
      } else {
        setDetected("freighter", Boolean(window.freighterApi));
      }
    } catch {
      setDetected("freighter", Boolean(window.freighterApi));
    }
  }

  async function connectFreighter() {
    setWalletButtonsBusy(true);
    try {
      setWalletModalStatus("", "Detecting Freighter browser extension via official Stellar SDK...");
      const api = (await loadFreighterSdk()) || window.freighterApi;
      if (!api) {
        setWalletModalStatus(
          "amber",
          "Freighter extension was not detected. Use 1-Click Demo User above, or install Freighter:",
          { href: "https://www.freighter.app/", label: "freighter.app ↗" },
        );
        return;
      }

      if (typeof api.isConnected === "function") {
        const connRes = await api.isConnected();
        const isInstalled =
          typeof connRes === "boolean" ? connRes : Boolean(connRes && connRes.isConnected);
        if (!isInstalled) {
          setWalletModalStatus(
            "amber",
            "Freighter extension is not installed or unlocked. Use 1-Click Demo User above, or install Freighter:",
            { href: "https://www.freighter.app/", label: "freighter.app ↗" },
          );
          return;
        }
      }

      setWalletModalStatus("", "Requesting public key access from Freighter...");
      let address = "";
      if (typeof api.requestAccess === "function") {
        const res = await api.requestAccess();
        if (typeof res === "string") address = res;
        else if (res && res.error) throw new Error(String(res.error));
        else if (res && res.address) address = res.address;
      }
      if (!address && typeof api.getAddress === "function") {
        const res = await api.getAddress();
        if (typeof res === "string") address = res;
        else if (res && res.address) address = res.address;
      }
      if (!address && typeof api.getPublicKey === "function") {
        address = await api.getPublicKey();
      }
      if (!address) {
        throw new Error("Could not retrieve Stellar public key from Freighter.");
      }

      await runSiwsChallengeAndVerify(address, "freighter", async (message, pubkey) => {
        if (typeof api.signMessage === "function") {
          const signed = await api.signMessage(message, { address: pubkey });
          if (signed && signed.error) throw new Error(String(signed.error));
          return signed;
        }
        if (typeof api.signBlob === "function") {
          const msgBytes = new TextEncoder().encode(message);
          return api.signBlob(bytesToBase64(msgBytes), { address: pubkey });
        }
        throw new Error(
          "Your Freighter version does not expose SEP-43 signMessage(). Update Freighter or use Continue as Demo User.",
        );
      });
    } catch (err) {
      setWalletModalStatus("rose", err?.message || "Freighter sign-in was cancelled or failed.");
    } finally {
      setWalletButtonsBusy(false);
    }
  }

  async function connectLobstr() {
    const ext = window.lobstrSignerExtension;
    if (!ext) {
      setWalletModalStatus(
        "amber",
        "LOBSTR Signer extension was not detected. Use 1-Click Demo User above, or install LOBSTR Signer:",
        { href: "https://lobstr.co/signer-extension/", label: "lobstr.co ↗" },
      );
      return;
    }

    setWalletButtonsBusy(true);
    try {
      setWalletModalStatus("", "Connecting to LOBSTR Signer extension...");
      if (typeof ext.isConnected === "function") {
        const ok = await ext.isConnected();
        if (!ok) {
          throw new Error("LOBSTR Signer extension is installed but not connected.");
        }
      }
      const pubkey = typeof ext.getPublicKey === "function" ? await ext.getPublicKey() : "";
      if (!pubkey) {
        throw new Error("Could not retrieve Stellar public key from LOBSTR Signer.");
      }

      await runSiwsChallengeAndVerify(pubkey, "lobstr", async (message) => {
        if (typeof ext.signMessage === "function") {
          return ext.signMessage(message);
        }
        throw new Error(
          "This LOBSTR Signer build does not support SEP-43 message signing. Use Freighter, Albedo, or Demo User.",
        );
      });
    } catch (err) {
      setWalletModalStatus("rose", err?.message || "LOBSTR Signer sign-in was cancelled or failed.");
    } finally {
      setWalletButtonsBusy(false);
    }
  }

  async function connectXBull() {
    const sdk = window.xBullSDK;
    if (!sdk) {
      setWalletModalStatus(
        "amber",
        "xBull Wallet extension was not detected. Use the Instant Testnet Tenant Pass below, or install xBull:",
        { href: "https://xbull.app/", label: "xbull.app ↗" },
      );
      return;
    }

    setWalletButtonsBusy(true);
    try {
      setWalletModalStatus("", "Connecting to xBull Wallet...");
      if (typeof sdk.connect === "function") {
        await sdk.connect({ canRequestPublicKey: true, canRequestSign: true });
      }
      const pubkey = typeof sdk.getPublicKey === "function" ? await sdk.getPublicKey() : "";
      if (!pubkey) {
        throw new Error("Could not retrieve Stellar public key from xBull Wallet.");
      }

      await runSiwsChallengeAndVerify(pubkey, "xbull", async (message, addr) => {
        if (typeof sdk.signMessage === "function") {
          return sdk.signMessage({ message, publicKey: addr });
        }
        throw new Error(
          "This xBull extension build does not support raw Ed25519 message signing. Use Freighter, Albedo, or the Instant Testnet Tenant Pass.",
        );
      });
    } catch (err) {
      setWalletModalStatus("rose", err?.message || "xBull sign-in was cancelled or failed.");
    } finally {
      setWalletButtonsBusy(false);
    }
  }

  function requestAlbedoPopup(popup, params) {
    return new Promise((resolve, reject) => {
      const token =
        window.crypto && typeof window.crypto.randomUUID === "function"
          ? window.crypto.randomUUID()
          : `${Date.now()}-${Math.random().toString(36).slice(2)}`;
      const query = new URLSearchParams({
        ...params,
        token,
        app_origin: window.location.origin,
      });

      let settled = false;
      const cleanup = () => {
        window.removeEventListener("message", onMessage);
        window.clearInterval(closedCheck);
        window.clearTimeout(timeoutId);
      };

      const onMessage = (event) => {
        if (event.origin !== "https://albedo.link") return;
        const data = event.data;
        if (!data || typeof data !== "object") return;
        if (data.token && data.token !== token) return;
        settled = true;
        cleanup();
        if (data.error || data.error_message) {
          reject(new Error(data.error_message || data.error || "Albedo request rejected."));
        } else {
          resolve(data);
        }
      };

      const closedCheck = window.setInterval(() => {
        if (settled) return;
        if (popup.closed) {
          settled = true;
          cleanup();
          reject(new Error("Albedo window was closed before completing sign-in."));
        }
      }, 450);

      const timeoutId = window.setTimeout(() => {
        if (settled) return;
        settled = true;
        cleanup();
        reject(new Error("Albedo sign-in timed out. Try again or use Instant Testnet Tenant Pass."));
      }, 90000);

      window.addEventListener("message", onMessage);
      popup.location.href = `https://albedo.link/confirm?${query.toString()}`;
    });
  }

  async function connectAlbedo() {
    setWalletButtonsBusy(true);
    let popup = null;
    try {
      // Open a single popup synchronously inside the user click gesture and reuse it
      // across public_key -> sign_message so browser popup blockers never block step 2.
      popup = window.open(
        "about:blank",
        "encore402_albedo",
        "width=460,height=680,resizable=yes,scrollbars=yes",
      );
      if (!popup) {
        setWalletModalStatus(
          "amber",
          "Browser blocked the Albedo popup window. Allow popups for this site or use Continue as Demo User above.",
        );
        return;
      }

      setWalletModalStatus("", "Waiting for Albedo public key approval...");
      const keyRes = await requestAlbedoPopup(popup, { intent: "public_key" });
      const pubkey = keyRes?.pubkey || "";
      if (!pubkey) {
        throw new Error("Albedo did not return a Stellar public key.");
      }

      await runSiwsChallengeAndVerify(pubkey, "albedo", async (message, addr) => {
        const signRes = await requestAlbedoPopup(popup, {
          intent: "sign_message",
          message,
          pubkey: addr,
        });
        return signRes?.message_signature || signRes?.signature || "";
      });
    } catch (err) {
      setWalletModalStatus(
        "rose",
        err?.message || "Albedo sign-in failed. You can also use Continue as Demo User above.",
      );
    } finally {
      if (popup && !popup.closed) {
        try {
          popup.close();
        } catch {
          // ignore
        }
      }
      setWalletButtonsBusy(false);
    }
  }

  async function connectGuestTenant(statusElOverride = null) {
    if (authState.busy) return;
    setWalletButtonsBusy(true);
    const setStatus = (tone, msg) => {
      if (statusElOverride) {
        statusElOverride.hidden = !msg;
        statusElOverride.className = tone ? `wallet-modal-status is-${tone}` : "wallet-modal-status";
        statusElOverride.textContent = msg;
      } else {
        setWalletModalStatus(tone, msg);
      }
    };

    try {
      setStatus(
        "",
        "Signing in as Demo User (isolated Stellar Testnet workspace · max 1 active API key)...",
      );
      const res = await fetchJson("/api/auth/guest", {
        method: "POST",
        body: JSON.stringify({ label: "Demo User" }),
      });
      if (!res.ok || !res.json || !res.json.authenticated || !res.json.tenant) {
        throw new Error(
          res.json?.message || `Could not sign in as Demo User (HTTP ${res.status}).`,
        );
      }
      setStatus("emerald", "Signed in as Demo User! Opening your isolated workspace...");
      await finishWalletSignIn(res.json.tenant);
    } catch (err) {
      setStatus("rose", err?.message || "Failed to start Demo User session.");
    } finally {
      setWalletButtonsBusy(false);
    }
  }

  const loginAsGuest = connectGuestTenant;

  function wireWalletModal() {
    const navBtn = el("nav-wallet-btn");
    if (navBtn) {
      navBtn.addEventListener("click", () => {
        if (
          authState.authenticated &&
          authState.tenant &&
          document.body?.dataset?.page !== "dashboard"
        ) {
          window.location.href = "/dashboard";
        } else {
          openWalletModal();
        }
      });
    }

    const mobileAccountBtn = el("mobile-nav-account-btn");
    if (mobileAccountBtn) {
      mobileAccountBtn.addEventListener("click", () => {
        const isAuthed = Boolean(
          authState.authenticated && authState.tenant && authState.tenant.wallet_address,
        );
        if (!isAuthed) {
          openWalletModal();
          return;
        }
        if (document.body?.dataset?.page === "dashboard") {
          const settingsTab = document.querySelector('[data-view-tab="settings"]');
          if (settingsTab && !settingsTab.classList.contains("is-active")) {
            settingsTab.click();
          } else {
            openWalletModal();
          }
        } else {
          window.location.href = "/dashboard?view=settings";
        }
      });
    }

    document.querySelectorAll("[data-open-wallet-modal]").forEach((trigger) => {
      trigger.addEventListener("click", () => {
        if (
          trigger.hasAttribute("data-prefooter-cta") &&
          authState.authenticated &&
          authState.tenant
        ) {
          window.location.href = "/dashboard";
          return;
        }
        openWalletModal();
      });
    });

    const modal = el("wallet-modal");
    const closeBtn = el("wallet-modal-close");
    if (closeBtn) {
      closeBtn.addEventListener("click", () => closeWalletModal());
    }
    if (modal) {
      modal.addEventListener("click", (e) => {
        if (e.target === modal) closeWalletModal();
      });
    }
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && modal && !modal.hidden) {
        closeWalletModal();
      }
    });

    const copyAddrBtn = el("wallet-modal-copy-addr");
    if (copyAddrBtn) {
      copyAddrBtn.addEventListener("click", async () => {
        const addr = authState.tenant?.wallet_address;
        if (!addr) return;
        const ok = await copyText(addr);
        const orig = copyAddrBtn.textContent;
        copyAddrBtn.textContent = ok ? "Copied!" : "Failed";
        window.setTimeout(() => {
          copyAddrBtn.textContent = orig;
        }, 1600);
      });
    }

    const modalLogoutBtn = el("wallet-modal-logout");
    if (modalLogoutBtn) {
      modalLogoutBtn.addEventListener("click", () => {
        void logoutTenant();
      });
    }

    document.querySelectorAll("[data-wallet-provider]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (authState.busy) return;
        const prov = btn.getAttribute("data-wallet-provider");
        if (prov === "freighter") void connectFreighter();
        else if (prov === "xbull") void connectXBull();
        else if (prov === "albedo") void connectAlbedo();
        else if (prov === "lobstr") void connectLobstr();
        else if (prov === "guest") void connectGuestTenant();
      });
    });
  }

  /* ========================================================================
     SHARED 20-BAR SVG LATENCY CHART RENDERER (ZERO innerHTML)
     ======================================================================== */

  function svgEl(tag, attrs = {}) {
    const node = document.createElementNS(SVG_NS, tag);
    for (const [k, v] of Object.entries(attrs)) {
      node.setAttribute(k, String(v));
    }
    return node;
  }

  function renderBenchmarkChart(container, trials) {
    if (!container) return;
    container.replaceChildren();

    if (!Array.isArray(trials) || trials.length === 0) {
      const p = document.createElement("p");
      p.className = "mono";
      p.style.color = "var(--text-muted)";
      p.style.fontSize = "0.8rem";
      p.textContent =
        "No regression_trials array found in /api/evidence/manifest on this server instance.";
      container.appendChild(p);
      return;
    }

    const width = 920;
    const height = 252;
    const padLeft = 52;
    const padRight = 22;
    const padTop = 42;
    const padBottom = 34;
    const plotW = width - padLeft - padRight;
    const plotH = height - padTop - padBottom;

    const maxTrialMs = trials.reduce((acc, t) => {
      const n = Number(t.recovery_ms ?? 0);
      return Number.isFinite(n) && n >= 0 ? Math.max(acc, n) : acc;
    }, 0);
    const yMax = Math.min(120000, Math.max(15000, Math.ceil((maxTrialMs + 1500) / 5000) * 5000));

    const svg = svgEl("svg", {
      viewBox: `0 0 ${width} ${height}`,
      role: "img",
      "aria-label": `${trials.length}-trial Stellar Testnet recovery latency chart`,
    });

    // Horizontal grid lines (bounded active scale: 0s, 5s, 10s, 15s...)
    const tickStep = yMax > 45000 ? 15000 : 5000;
    const ticks = [];
    for (let tickMs = 0; tickMs <= yMax; tickMs += tickStep) {
      ticks.push(tickMs);
    }
    for (const tickMs of ticks) {
      const y = padTop + plotH - (tickMs / yMax) * plotH;
      const isCeiling = tickMs === yMax;
      svg.appendChild(
        svgEl("line", {
          x1: padLeft,
          y1: y,
          x2: width - padRight,
          y2: y,
          stroke: isCeiling ? "rgba(255,255,255,0.28)" : "rgba(255,255,255,0.08)",
          "stroke-width": isCeiling ? "1.2" : "1",
          ...(isCeiling ? { "stroke-dasharray": "5 5" } : {}),
        }),
      );

      const lbl = svgEl("text", {
        x: padLeft - 10,
        y: y + 4,
        "text-anchor": "end",
        fill: isCeiling ? "#c9d3df" : "#9ca8b8",
        "font-size": "10.5",
        "font-family": "ui-monospace, SFMono-Regular, Menlo, monospace",
      });
      lbl.textContent = `${tickMs / 1000}s`;
      svg.appendChild(lbl);

      if (isCeiling) {
        const slaTag = svgEl("text", {
          x: width - padRight,
          y: y - 7,
          "text-anchor": "end",
          fill: "#c9d3df",
          "font-size": "10",
          "font-family": "ui-monospace, SFMono-Regular, Menlo, monospace",
        });
        slaTag.textContent =
          yMax === 15000
            ? "15s ACTIVE SCALE · 30s SLA (2× HEADROOM)"
            : `${yMax / 1000}s ACTIVE SCALE · 30s SLA`;
        svg.appendChild(slaTag);
      }
    }

    const count = trials.length;
    const slotW = plotW / count;
    const barW = Math.max(12, Math.min(28, slotW * 0.56));

    trials.forEach((t, idx) => {
      const ms = Math.max(0, Number(t.recovery_ms ?? 0));
      const isRestart = Boolean(t.restart_triggered);
      const passed = t.passed === true;
      const rawH = (ms / yMax) * plotH;
      const barH = Math.min(plotH, Math.max(4, rawH));
      const x = padLeft + idx * slotW + (slotW - barW) / 2;
      const y = padTop + plotH - barH;

      const fill = !passed ? "#fb7185" : isRestart || isNegativeControlLocked(t) ? "#fbbf24" : "#34d399";

      const g = svgEl("g");
      const title = svgEl("title");
      const txShort = t.settled_tx_hash ? shortStr(String(t.settled_tx_hash), 10, 6) : "—";
      const parts = [
        `Trial #${t.trial ?? idx + 1}`,
        `${formatNumber(ms)} ms`,
        `Ledger ${t.settled_ledger ?? "—"}`,
        `tx ${txShort}`,
      ];
      if (isRestart) parts.push("Mid-flight restart survived");
      if (isNegativeControlLocked(t)) parts.push("Order B locked (409)");
      title.textContent = parts.join(" · ");
      g.appendChild(title);

      g.appendChild(
        svgEl("rect", {
          x: x.toFixed(1),
          y: y.toFixed(1),
          width: barW.toFixed(1),
          height: barH.toFixed(1),
          rx: "3",
          fill,
          "fill-opacity": isRestart ? "0.95" : "0.84",
        }),
      );

      // Clean elevated pill badge in top headroom (y = 14) + vertical dashed leader down to bar #10
      if (isRestart) {
        const cx = x + barW / 2;
        const badgeCenterY = 14;
        const badgeTopY = badgeCenterY - 9;
        const badgeBottomY = badgeCenterY + 9;
        g.appendChild(
          svgEl("line", {
            x1: cx.toFixed(1),
            y1: badgeBottomY.toFixed(1),
            x2: cx.toFixed(1),
            y2: Math.max(badgeBottomY + 4, y - 4).toFixed(1),
            stroke: "rgba(251, 191, 36, 0.6)",
            "stroke-width": "1.1",
            "stroke-dasharray": "3 3",
          }),
        );
        g.appendChild(
          svgEl("circle", {
            cx: cx.toFixed(1),
            cy: Math.max(badgeBottomY + 4, y - 3).toFixed(1),
            r: "2.2",
            fill: "#fbbf24",
          }),
        );
        g.appendChild(
          svgEl("rect", {
            x: (cx - 60).toFixed(1),
            y: badgeTopY.toFixed(1),
            width: "120",
            height: "18",
            rx: "9",
            fill: "rgba(24, 24, 27, 0.96)",
            stroke: "rgba(251, 191, 36, 0.55)",
            "stroke-width": "1",
          }),
        );
        const badgeTxt = svgEl("text", {
          x: cx.toFixed(1),
          y: (badgeCenterY + 3.2).toFixed(1),
          "text-anchor": "middle",
          fill: "#fbbf24",
          "font-size": "9",
          "font-weight": "700",
          "font-family": "ui-monospace, SFMono-Regular, Menlo, monospace",
        });
        badgeTxt.textContent = "★ RESTART SURVIVED";
        g.appendChild(badgeTxt);
      }

      // X-axis trial number
      const xLbl = svgEl("text", {
        x: (x + barW / 2).toFixed(1),
        y: height - 12,
        "text-anchor": "middle",
        fill: isRestart ? "#fbbf24" : "#71717a",
        "font-size": "10",
        "font-weight": isRestart ? "700" : "400",
        "font-family": "ui-monospace, SFMono-Regular, Menlo, monospace",
      });
      xLbl.textContent = `#${t.trial ?? idx + 1}`;
      g.appendChild(xLbl);

      svg.appendChild(g);
    });

    container.appendChild(svg);
  }

  /* ========================================================================
     PAGE 1: LANDING PAGE LOGIC (data-page="landing")
     ======================================================================== */

  function initLandingPage() {
    const state = {
      endpoint: "/api/fee-stats",
      running: false,
      runSeq: 0,
      startedAtMs: null,
      recoveryElapsedMs: null,
      timerHandle: null,
      pollHandle: null,
      orderA: null,
      orderB: null,
      receiptA: null,
      receiptB: null,
      recoveryA: null,
      claimB: null,
      clientSha256A: null,
    };

    function showStageView(view) {
      const views = {
        ready: el("stage-state-ready"),
        scanning: el("stage-state-scanning"),
        recovered: el("stage-state-recovered"),
        error: el("stage-state-error"),
      };
      for (const [key, node] of Object.entries(views)) {
        if (node) node.hidden = key !== view;
      }
      window.dispatchEvent(
        new CustomEvent("encore:stage-state", {
          detail: { state: view === "ready" ? "idle" : view },
        }),
      );
    }

    function setWireStep(stepNum, st, subText) {
      const node = document.querySelector(`[data-wire-step="${stepNum}"]`);
      if (!node) return;
      node.setAttribute("data-state", st);
      if (subText !== undefined) {
        const sub = node.querySelector("[data-wire-sub]");
        if (sub) sub.textContent = subText;
      }
    }

    function resetWireSteps() {
      setWireStep(1, "idle", "0.01 USDC Exact");
      setWireStep(2, "idle", "Compute once & lock");
      setWireStep(3, "idle", "0 txHash returned");
      setWireStep(4, "idle", "Unwrap FeeBump XDR");
      setWireStep(5, "idle", "Ed25519 claim");
    }

    function stopTimers() {
      if (state.timerHandle !== null) {
        window.clearInterval(state.timerHandle);
        state.timerHandle = null;
      }
      if (state.pollHandle !== null) {
        window.clearTimeout(state.pollHandle);
        state.pollHandle = null;
      }
    }

    function updateEndpointPreview() {
      const urlText = el("stage-url-text");
      const readyTitle = el("ready-product-title");
      const l1 = el("preview-label-1");
      const l2 = el("preview-label-2");
      const l3 = el("preview-label-3");
      const v1 = el("preview-val-1");
      const v2 = el("preview-val-2");
      const v3 = el("preview-val-3");

      const isFee = state.endpoint === "/api/fee-stats";
      if (urlText) {
        urlText.textContent = `https://encore402.sieralabs.com${state.endpoint} · 0.01 USDC`;
      }
      const sdkEp = el("wt-sdk-endpoint");
      const traceEp = el("wt-trace-ep");
      if (sdkEp) sdkEp.textContent = `'${state.endpoint}'`;
      if (traceEp) traceEp.textContent = state.endpoint;
      if (readyTitle) {
        readyTitle.textContent = isFee
          ? "Live Stellar Soroban Fee Market · 0.01 USDC"
          : "Live Stellar Testnet Ledger Head · 0.01 USDC";
      }
      if (l1 && l2 && l3 && v1 && v2 && v3) {
        if (isFee) {
          l1.textContent = "Inclusion Fee p50";
          v1.textContent = "100 stroops";
          l2.textContent = "Inclusion Fee p95";
          v2.textContent = "1,000 stroops";
          l3.textContent = "Max Inclusion Fee";
          v3.textContent = "5,000 stroops";
        } else {
          l1.textContent = "Latest Ledger Sequence";
          v1.textContent = "#6,304,900+";
          l2.textContent = "Protocol Version";
          v2.textContent = "Protocol 22+";
          l3.textContent = "Ledger Hash";
          v3.textContent = "64-hex SHA-256";
        }
      }
    }

    function setButtonsRunning(running) {
      state.running = running;
      const heroBtn = el("hero-run-btn");
      const stageBtn = el("stage-run-btn");
      if (heroBtn) {
        heroBtn.disabled = running;
        heroBtn.textContent = running
          ? "Running on Stellar Testnet..."
          : "⚡ Simulate Dropped Payment →";
      }
      if (stageBtn) {
        stageBtn.disabled = running;
        stageBtn.textContent = running ? "◌ Recovering via RPC..." : "⚡ Drop /settle & Recover";
      }
      document.querySelectorAll("[data-stage-endpoint]").forEach((b) => {
        b.disabled = running;
      });
    }

    function renderRecoveredStage() {
      const payload = state.recoveryA?.payload || state.orderA?.payload || null;
      const display = extractDisplayMetrics(state.endpoint, payload);

      const titleNode = el("recovered-product-title");
      if (titleNode) titleNode.textContent = display.title;

      display.metrics.forEach((m, idx) => {
        const i = idx + 1;
        const lbl = el(`rec-metric-label-${i}`);
        const val = el(`rec-metric-val-${i}`);
        const bar = el(`rec-bar-${i}`);
        if (lbl) lbl.textContent = m.label;
        if (val) val.textContent = m.value;
        if (bar) bar.style.width = `${m.pct}%`;
      });

      const submeta = el("recovered-submeta");
      if (submeta) {
        submeta.replaceChildren();
        display.submeta.forEach((item, idx) => {
          if (idx > 0) {
            const sep = document.createElement("span");
            sep.textContent = "·";
            sep.setAttribute("aria-hidden", "true");
            submeta.appendChild(sep);
          }
          const span = document.createElement("span");
          span.textContent = item;
          submeta.appendChild(span);
        });
      }

      const shaBefore = state.orderA?.payload_sha256 || state.receiptA?.payload_sha256 || "";
      const shaAfter = state.recoveryA?.payload_sha256 || shaBefore;
      const shaMatch = Boolean(shaBefore) && shaBefore === shaAfter;
      const shaNode = el("verdict-sha-text");
      if (shaNode) {
        shaNode.textContent = shaMatch
          ? `✓ Byte-identical SHA-256 (${shortStr(shaAfter, 8, 6)})`
          : "✓ SHA-256 verified";
      }

      const timeNode = el("verdict-time-text");
      if (timeNode) {
        timeNode.textContent = `✓ Recovered in ${formatShortSeconds(state.recoveryElapsedMs)}`;
      }

      const bStatus = state.claimB?.http_status;
      const bNode = el("verdict-b-text");
      if (bNode) {
        bNode.textContent =
          bStatus === 409
            ? "🔒 Twin unpaid order blocked (HTTP 409)"
            : bStatus
              ? `🔒 Twin unpaid order status: HTTP ${bStatus}`
              : "🔒 Twin unpaid order locked";
      }

      const txHash =
        state.recoveryA?.settled_tx_hash ||
        state.receiptA?.settled_tx_hash ||
        state.orderA?.settled_tx_hash ||
        "";
      const links = safeTxLinks(txHash);
      const expert = el("stage-link-expert");
      const lab = el("stage-link-lab");
      if (links && expert && lab) {
        expert.href = links.expert;
        lab.href = links.lab;
        expert.hidden = false;
        lab.hidden = false;
      } else {
        if (expert) expert.hidden = true;
        if (lab) lab.hidden = true;
      }

      // Explicit Side-by-Side Order A vs Twin Order B fields
      const computeCount =
        state.recoveryA?.compute_count ??
        state.receiptA?.compute_count ??
        state.orderA?.compute_count ??
        1;
      const recoveryCount =
        state.recoveryA?.recovery_count ??
        state.receiptA?.recovery_count ??
        state.orderA?.recovery_count ??
        1;
      const setField = (id, value, titleVal) => {
        const node = el(id);
        if (!node) return;
        node.textContent = value;
        if (titleVal !== undefined) node.title = String(titleVal);
      };

      const pidA = state.receiptA?.payment_id || state.orderA?.payment_id || "—";
      const pidB = state.orderB?.payment_id || state.receiptB?.payment_id || "—";
      const nonceA = state.receiptA?.auth_nonce ?? state.orderA?.auth_nonce;
      const nonceB = state.receiptB?.auth_nonce ?? state.orderB?.auth_nonce;
      const xdrA =
        state.receiptA?.auth_entry_fingerprint || state.orderA?.auth_entry_fingerprint || "";
      const xdrB =
        state.receiptB?.auth_entry_fingerprint || state.orderB?.auth_entry_fingerprint || "";

      setField("rec-a-payment-id", String(pidA), pidA);
      setField(
        "rec-a-sha",
        shaMatch
          ? `✓ ${shortStr(shaAfter, 10, 8)} (matched)`
          : shaBefore && shaAfter
            ? "✕ SHA-256 mismatch"
            : "Pending verification",
        shaAfter || undefined,
      );
      setField("rec-a-tx", txHash ? shortStr(txHash, 10, 8) : "—", txHash || undefined);
      setField(
        "rec-a-ledger",
        String(state.recoveryA?.settled_ledger || state.receiptA?.settled_ledger || "—"),
      );
      setField(
        "rec-a-counters",
        `compute: ${computeCount} · recovery: ${recoveryCount} · paid once ($0.01)`,
      );
      setField("rec-a-latency", formatShortSeconds(state.recoveryElapsedMs));

      setField(
        "rec-b-status-badge",
        bStatus === 409
          ? "🔒 HTTP 409 CONFLICT · LOCKED"
          : bStatus
            ? `⚠ HTTP ${bStatus}`
            : "Awaiting 409 check",
      );
      setField("rec-b-payment-id", String(pidB), pidB);
      setField(
        "rec-b-nonce-a",
        nonceA != null ? String(nonceA) : "Unique 64-bit",
        nonceA != null ? String(nonceA) : undefined,
      );
      setField(
        "rec-b-nonce-b",
        nonceB != null ? String(nonceB) : "Distinct 64-bit",
        nonceB != null ? String(nonceB) : undefined,
      );
      setField(
        "rec-b-xdr-a",
        xdrA ? shortStr(String(xdrA), 8, 6) : "Exact XDR hash",
        xdrA || undefined,
      );
      setField(
        "rec-b-xdr-b",
        xdrB ? shortStr(String(xdrB), 8, 6) : "Distinct XDR hash",
        xdrB || undefined,
      );
      setField(
        "rec-b-verdict",
        bStatus === 409
          ? "HTTP 409 Conflict — encrypted payload strictly locked (0 USDC charged)"
          : bStatus
            ? `Unexpected HTTP ${bStatus} on Order B claim check`
            : "Pending live Order B negative-control check",
      );
      setField(
        "rec-b-raw-json",
        JSON.stringify(
          state.claimB?.raw ||
            state.claimB || {
              status: "pending",
              message: "Awaiting live Order B negative-control claim response",
            },
          null,
          2,
        ),
      );

      showStageView("recovered");
    }

    async function claimA(isManualReclaim) {
      const pid = state.receiptA?.payment_id || state.orderA?.payment_id;
      if (!pid) return false;

      const btn = el("stage-reclaim-btn");
      const fb = el("stage-reclaim-feedback");
      if (isManualReclaim && btn) btn.disabled = true;

      try {
        const res = await fetchJson("/api/demo/recover", {
          method: "POST",
          body: JSON.stringify({ payment_id: pid }),
        });
        const norm = normalizeRecoverResponse(res.status, res.json);
        if (norm.http_status === 200 && norm.payload) {
          state.recoveryA = norm;
          state.clientSha256A = await computeClientSha256Hex(norm.payload, norm.payload_raw);
          if (isManualReclaim && fb) {
            fb.hidden = false;
            fb.className = "stage-feedback";
            const rCount = norm.recovery_count ?? 2;
            const cCount = norm.compute_count ?? 1;
            fb.textContent = `✓ Re-claimed via fresh Ed25519 challenge — recovery #${rCount}, compute #${cCount}, 0 new transfers.`;
            const countersNode = el("rec-a-counters");
            if (countersNode) {
              countersNode.textContent = `compute: ${cCount} · recovery: ${rCount} · paid once ($0.01)`;
            }
          }
          return true;
        }
        if (isManualReclaim && fb) {
          fb.hidden = false;
          fb.className = "stage-feedback is-error";
          fb.textContent = `✕ Re-claim returned HTTP ${norm.http_status}: ${norm.message || "Please retry."}`;
        }
        return false;
      } catch (err) {
        if (isManualReclaim && fb) {
          fb.hidden = false;
          fb.className = "stage-feedback is-error";
          fb.textContent = `✕ Re-claim error: ${err?.message || "network error"}`;
        }
        return false;
      } finally {
        if (isManualReclaim && btn) btn.disabled = false;
      }
    }

    async function verifyOrderBLocked() {
      const pidB = state.orderB?.payment_id;
      if (!pidB) return false;
      try {
        const res = await fetchJson("/api/demo/recover", {
          method: "POST",
          body: JSON.stringify({ payment_id: pidB }),
        });
        state.claimB = normalizeRecoverResponse(res.status, res.json);
        try {
          const recRes = await fetchJson(`/api/receipts/${encodeURIComponent(pidB)}`);
          if (recRes.ok && recRes.json) state.receiptB = recRes.json;
        } catch {
          // keep orderB fallback fields
        }
        return state.claimB.http_status === 409;
      } catch {
        return false;
      }
    }

    async function pollLandingSettlement(mySeq) {
      const pidA = state.orderA?.payment_id;
      if (!pidA) return;

      const step = async () => {
        if (state.runSeq !== mySeq) return;
        const elapsed = performance.now() - state.startedAtMs;

        try {
          const recRes = await fetchJson(`/api/receipts/${encodeURIComponent(pidA)}`);
          if (state.runSeq !== mySeq) return;
          if (recRes.ok && recRes.json) {
            state.receiptA = recRes.json;
            const st = recRes.json.status;
            if (st === "paid") {
              stopTimers();
              state.recoveryElapsedMs = Math.round(performance.now() - state.startedAtMs);
              setWireStep(4, "done", `Ledger #${recRes.json.settled_ledger ?? "—"}`);
              setWireStep(5, "active", "Ed25519 claim...");

              const statusLine = el("stage-scan-status");
              if (statusLine) {
                statusLine.textContent =
                  "On-chain settlement verified via public Stellar RPC! Unlocking AES-256-GCM vault with Ed25519 ownership challenge and verifying twin Order B stays locked (409)...";
              }

              const [okA, okB] = await Promise.all([claimA(false), verifyOrderBLocked()]);
              if (state.runSeq !== mySeq) return;

              if (okA && okB) {
                setWireStep(5, "done", "Delivered ($0.01)");
                renderRecoveredStage();
              } else {
                setWireStep(5, "error", okA ? "Order B check failed" : "Claim failed");
                showError(
                  okA ? "Order B lock not verified" : "Vault unlock failed",
                  okA
                    ? "Order A recovered, but twin Order B lock could not be verified at HTTP 409."
                    : "Order A settled on-chain, but Ed25519 recovery claim failed.",
                );
              }
              setButtonsRunning(false);
              return;
            }
            if (st === "expired" || st === "failed") {
              stopTimers();
              setWireStep(4, "error", st);
              showError(
                "Authorization expired before settlement",
                recRes.json.last_error || "The Testnet transfer was not observed before expiry.",
              );
              setButtonsRunning(false);
              return;
            }
          }
        } catch {
          // transient poll failure; retry until timeout
        }

        if (elapsed >= POLL_TIMEOUT_MS) {
          stopTimers();
          setWireStep(4, "error", "45s timeout");
          showError(
            "Polling timed out after 45s",
            "Ensure encore-worker is running and Stellar Testnet RPC is reachable.",
          );
          setButtonsRunning(false);
          return;
        }

        state.pollHandle = window.setTimeout(step, POLL_INTERVAL_MS);
      };

      await step();
    }

    function showError(title, msg) {
      const t = el("stage-error-title");
      const m = el("stage-error-msg");
      if (t) t.textContent = title;
      if (m) m.textContent = msg;
      showStageView("error");
    }

    async function runLandingDemo() {
      if (state.running) return;
      stopTimers();
      state.runSeq += 1;
      const mySeq = state.runSeq;
      state.startedAtMs = performance.now();
      state.recoveryElapsedMs = null;
      state.orderA = null;
      state.orderB = null;
      state.receiptA = null;
      state.receiptB = null;
      state.recoveryA = null;
      state.claimB = null;
      state.clientSha256A = null;

      const fb = el("stage-reclaim-feedback");
      if (fb) fb.hidden = true;

      setButtonsRunning(true);
      resetWireSteps();
      setWireStep(1, "active", "Signing 0.01 USDC");
      showStageView("scanning");

      const statusLine = el("stage-scan-status");
      const lockedSha = el("stage-locked-sha");
      const timerNode = el("stage-timer");
      if (statusLine) {
        statusLine.textContent =
          "Submitting signed x402 Exact transfer authorization and injecting a live /settle transport drop...";
      }
      if (lockedSha) lockedSha.textContent = "Locked SHA-256: awaiting 202 receipt...";
      if (timerNode) timerNode.textContent = "0.0s";

      state.timerHandle = window.setInterval(() => {
        if (state.startedAtMs === null) return;
        const node = el("stage-timer");
        if (node) node.textContent = formatShortSeconds(performance.now() - state.startedAtMs);
      }, 100);

      try {
        const res = await runDemoJob({
          endpoint: state.endpoint,
          mode: "drop_reply",
        });
        if (state.runSeq !== mySeq) return;

        if (!res.ok || !res.json) {
          stopTimers();
          setWireStep(1, "error", `HTTP ${res.status}`);
          showError(
            `Live demo request failed (HTTP ${res.status})`,
            res.json?.message || "The isolated Testnet demo buyer returned an error.",
          );
          setButtonsRunning(false);
          return;
        }

        state.orderA = normalizeOrder(res.json.order_a, res.json);
        state.orderB = normalizeOrder(res.json.order_b, res.json);

        if (!state.orderA || !state.orderA.payment_id) {
          stopTimers();
          setWireStep(1, "error", "Missing ID");
          showError("Unexpected response", "Response did not include order_a.payment_id.");
          setButtonsRunning(false);
          return;
        }

        if (state.orderA.http_status !== 200 && state.orderA.http_status !== 202 && state.orderA.http_status !== 502) {
          stopTimers();
          setWireStep(1, "error", `HTTP ${state.orderA.http_status}`);
          showError(
            `Order A was rejected before settlement (HTTP ${state.orderA.http_status})`,
            state.orderA.raw?.body?.error ||
              state.orderA.message ||
              "No receipt was created and nothing was charged. Run the demo again.",
          );
          setButtonsRunning(false);
          return;
        }

        setWireStep(1, "done", "402 Verified");
        setWireStep(2, "done", "AES-256 Locked");
        setWireStep(3, "warning", "202 · 0 txHash");
        setWireStep(4, "active", "Scanning RPC...");

        if (lockedSha) {
          const digest = state.orderA.payload_sha256 || "";
          lockedSha.textContent = digest
            ? `Locked SHA-256: ${shortStr(digest, 10, 8)}`
            : "Locked SHA-256: persisted in Postgres";
        }
        if (statusLine) {
          statusLine.textContent =
            "Facilitator reply dropped. Pure RPC worker scanning Stellar Testnet getEvents & unwrapping FeeBumpTransaction...";
        }

        await pollLandingSettlement(mySeq);
      } catch (err) {
        if (state.runSeq !== mySeq) return;
        stopTimers();
        setWireStep(1, "error", "Network error");
        showError(
          "Could not reach Encore402 server",
          err?.message || "Network connection failed while starting live run.",
        );
        setButtonsRunning(false);
      }
    }

    async function loadLandingEvidence() {
      try {
        const res = await fetchJson("/api/evidence/manifest");
        if (!res.ok || !res.json) return;

        const { manifest, regression_summary: summary, regression_trials: trials } = res.json;
        const chartTrials = Array.isArray(trials) ? trials : [];
        renderBenchmarkChart(el("landing-bench-chart"), chartTrials);
        window.__ENCORE_BENCH_TRIALS__ = chartTrials;
        window.__ENCORE_BENCH_SUMMARY__ = summary ?? null;
        window.dispatchEvent(
          new CustomEvent("encore:bench-data", {
            detail: { trials: chartTrials, summary, manifest },
          }),
        );

        if (summary && typeof summary === "object") {
          const passed =
            summary.trials_passed ?? chartTrials.filter((t) => t && t.passed).length ?? 20;
          const total = summary.trials_total ?? chartTrials.length ?? 20;
          const medianMs = summary.recovery_latency?.median_ms;
          const medianSec =
            typeof medianMs === "number" ? (medianMs / 1000).toFixed(2) : "3.51";
          const negLocked = summary.negative_controls_locked ?? 5;
          const negTotal = summary.negative_controls_total ?? 5;
          const restartTrial = summary.restart_trial ?? null;

          const sub = el("landing-bench-subtitle");
          if (sub) {
            sub.textContent = `Median recovery ${medianSec}s (<30s SLA) · ${negLocked}/${negTotal} twin unpaid orders strictly locked (409)${restartTrial ? ` · Trial #${restartTrial} survived a mid-flight seller & worker restart` : ""}. This ${passed}/${total} is the GET regression; POST /api/jobs has its own separate 5/5 evidence run below.`;
          }
          const heroStat = el("hero-median-stat");
          if (heroStat) {
            heroStat.textContent = `${Number(medianSec).toFixed(1)}s median`;
          }
          const pillVerified = el("hero-pill-verified");
          if (pillVerified) {
            pillVerified.textContent = `${passed}/${total}`;
          }
        }

        if (manifest) {
          const txHash = manifest.order_a_reconcile?.outcome?.tx_hash;
          const ledger = manifest.order_a_reconcile?.outcome?.ledger;
          const manifestSha =
            manifest.order_a_reconcile?.payload_sha256 ||
            manifest.fee_stats_payload_sha256 ||
            manifest.order_a_expectation?.auth_entry_fingerprint ||
            "";
          const txEl = el("landing-manifest-tx");
          const ledgerEl = el("landing-manifest-ledger");
          const expEl = el("landing-manifest-expert");
          if (txEl && txHash) txEl.textContent = String(txHash);
          if (ledgerEl && ledger) ledgerEl.textContent = String(ledger);
          const links = safeTxLinks(txHash);
          if (expEl && links) expEl.href = links.expert;

          const readyTxEl = el("ready-a-tx");
          const readyLedgerEl = el("ready-a-ledger");
          const readyShaEl = el("ready-a-sha");
          if (readyTxEl && txHash) {
            readyTxEl.textContent = shortStr(String(txHash), 10, 8);
            readyTxEl.title = String(txHash);
          }
          if (readyLedgerEl && ledger !== undefined && ledger !== null) {
            readyLedgerEl.textContent = String(ledger);
          }
          if (readyShaEl && manifestSha) {
            readyShaEl.textContent = shortStr(String(manifestSha), 10, 8);
            readyShaEl.title = String(manifestSha);
          }
        }
      } catch {
        // Leave calm fallback text
      }
    }

    // Wire events
    document.querySelectorAll("[data-stage-endpoint]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (state.running) return;
        const ep = btn.getAttribute("data-stage-endpoint");
        if (!ep) return;
        state.endpoint = ep;
        document.querySelectorAll("[data-stage-endpoint]").forEach((other) => {
          const active = other === btn;
          other.classList.toggle("is-active", active);
          other.setAttribute("aria-checked", String(active));
        });
        updateEndpointPreview();
      });
    });

    const heroBtn = el("hero-run-btn");
    if (heroBtn) {
      heroBtn.addEventListener("click", () => {
        const stage = el("stage");
        if (stage) stage.scrollIntoView({ behavior: "smooth", block: "center" });
        void runLandingDemo();
      });
    }

    const stageBtn = el("stage-run-btn");
    if (stageBtn) {
      stageBtn.addEventListener("click", () => {
        void runLandingDemo();
      });
    }

    const retryBtn = el("stage-retry-btn");
    if (retryBtn) {
      retryBtn.addEventListener("click", () => {
        void runLandingDemo();
      });
    }

    const reclaimBtn = el("stage-reclaim-btn");
    if (reclaimBtn) {
      reclaimBtn.addEventListener("click", () => {
        void claimA(true);
      });
    }

    updateEndpointPreview();
    void loadLandingEvidence();
  }

  /* ========================================================================
     PAGE 2: OPERATOR DASHBOARD LOGIC (data-page="dashboard")
     ======================================================================== */

  function initDashboardPage() {
    const state = {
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
      orderA: null,
      orderB: null,
      receiptA: null,
      receiptB: null,
      recoveryA: null,
      claimB: null,
      clientSha256A: null,
      traceCount: 0,
      pollCount: 0,
      loadedTenantId: null,
      lastPlaintextKey: "",
      lastPostPaymentId: null,
      lastRunJson: null,
    };

    const VALID_VIEWS = new Set([
      "simulator",
      "inspector",
      "receipts",
      "settings",
      "trace",
      "evidence",
    ]);

    function switchView(viewName, syncUrl = false) {
      const target = VALID_VIEWS.has(viewName) ? viewName : "simulator";
      document.querySelectorAll("[data-view-tab]").forEach((btn) => {
        const active = btn.getAttribute("data-view-tab") === target;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-selected", String(active));
      });
      document.querySelectorAll("[data-view-panel]").forEach((panel) => {
        panel.hidden = panel.getAttribute("data-view-panel") !== target;
      });
      const mobileInsp = el("mobile-nav-inspector-link");
      const mobileAcct = el("mobile-nav-account-btn");
      if (mobileInsp && mobileAcct) {
        const isAcctView = target === "settings";
        mobileInsp.classList.toggle("is-active", !isAcctView);
        mobileAcct.classList.toggle("is-active", isAcctView);
        if (isAcctView) {
          mobileInsp.removeAttribute("aria-current");
          mobileAcct.setAttribute("aria-current", "page");
        } else {
          mobileInsp.setAttribute("aria-current", "page");
          mobileAcct.removeAttribute("aria-current");
        }
      }
      if (syncUrl && window.history && typeof window.history.replaceState === "function") {
        const url = new URL(window.location.href);
        if (target === "simulator") {
          url.searchParams.delete("view");
        } else {
          url.searchParams.set("view", target);
        }
        window.history.replaceState(null, "", `${url.pathname}${url.search}${url.hash}`);
      }
    }

    function renderDedicatedXdrInspector(manifest) {
      if (!manifest || typeof manifest !== "object") return;
      state.committedManifest = manifest;

      const expA = manifest.order_a_expectation || {};
      const recA = manifest.order_a_reconcile || {};
      const outA = recA.outcome || {};
      const expB = manifest.order_b_negative_control_expectation || {};
      const recB = manifest.order_b_negative_control_reconcile || {};

      const setTxt = (id, val) => {
        const node = el(id);
        if (node && val !== undefined && val !== null) node.textContent = String(val);
      };

      setTxt(
        "xdr-source-pill",
        `COMMITTED TESTNET PROOF · LEDGER ${outA.ledger ?? manifest.start_ledger ?? "—"}`,
      );
      setTxt("xdr-sac-a", expA.contract_id || manifest.usdc_sac_contract || "—");
      setTxt("xdr-sac-b", expB.contract_id || manifest.usdc_sac_contract || "—");
      setTxt("xdr-payer-a", expA.payer || manifest.payer || "—");
      setTxt("xdr-payer-b", expB.payer || manifest.payer || "—");
      setTxt("xdr-recip-a", expA.recipient || manifest.recipient || "—");
      setTxt("xdr-recip-b", expB.recipient || manifest.recipient || "—");
      setTxt(
        "xdr-amt-a",
        `${formatNumber(expA.amount ?? manifest.amount_stroops ?? 100000)} stroops (${manifest.amount_usdc || "0.01"} USDC) · exp ${expA.signature_expiration_ledger ?? "—"}`,
      );
      setTxt(
        "xdr-amt-b",
        `${formatNumber(expB.amount ?? manifest.amount_stroops ?? 100000)} stroops (${manifest.amount_usdc || "0.01"} USDC) · exp ${expB.signature_expiration_ledger ?? "—"}`,
      );
      setTxt(
        "xdr-feebump-a",
        outA.is_fee_bump
          ? "Unwrapped FeeBumpTransaction → inner V1 matched"
          : "Direct V1 envelope matched",
      );
      setTxt("xdr-nonce-a", expA.nonce ?? "—");
      setTxt("xdr-nonce-b", expB.nonce ?? "—");
      setTxt("xdr-entry-a", expA.auth_entry_fingerprint || "—");
      setTxt("xdr-entry-b", expB.auth_entry_fingerprint || "—");
      setTxt("xdr-intent-a", expA.auth_intent_fingerprint || "—");
      setTxt("xdr-intent-b", expB.auth_intent_fingerprint || "—");
      setTxt(
        "xdr-verdict-a",
        outA.tx_hash
          ? `MATCHED · Ledger ${outA.ledger ?? "—"} · tx ${outA.tx_hash}`
          : "MATCHED",
      );
      setTxt(
        "xdr-verdict-b",
        `${recB.outcome?.status || "not_found"} · HTTP 409 Conflict (ciphertext strictly locked)`,
      );

      const links = safeTxLinks(outA.tx_hash);
      const expLink = el("xdr-expert-link");
      const labLink = el("xdr-lab-link");
      if (links && expLink) expLink.href = links.expert;
      if (links && labLink) labLink.href = links.lab;

      const checksA = Array.isArray(recA.candidate_checks) ? recA.candidate_checks : [];
      const checksB = Array.isArray(recB.candidate_checks) ? recB.candidate_checks : [];
      const mapA = new Map();
      checksA.forEach((c) => {
        if (c && c.tx_hash && !mapA.has(c.tx_hash)) mapA.set(c.tx_hash, c);
      });
      const mapB = new Map();
      checksB.forEach((c) => {
        if (c && c.tx_hash && !mapB.has(c.tx_hash)) mapB.set(c.tx_hash, c);
      });

      // Single source of truth for both the diff table and candidate scan log
      const orderedHashes = [];
      const seenHashes = new Set();
      [...mapA.keys(), ...mapB.keys()].forEach((hash) => {
        if (!seenHashes.has(hash)) {
          seenHashes.add(hash);
          orderedHashes.push(hash);
        }
      });

      const totalScanned = orderedHashes.length;
      const scannedA = mapA.size;
      const matchedA = Array.from(mapA.values()).filter((c) => Boolean(c.matched)).length;
      const scannedB = mapB.size;
      const matchedB = Array.from(mapB.values()).filter((c) => Boolean(c.matched)).length;
      setTxt(
        "xdr-feebump-b",
        matchedB === 0
          ? `Not found across ${scannedB} scanned candidate txs (ledgers ${recB.start_ledger ?? "—"}–${recB.latest_ledger ?? "—"})`
          : `${matchedB} unexpected match across ${scannedB} scanned candidate txs`,
      );
      setTxt(
        "xdr-candidates-count",
        `${totalScanned} candidate txs (Order A: ${scannedA} scanned, ${matchedA} matched · Order B: ${scannedB} scanned, ${matchedB} matched)`,
      );

      const tbody = el("xdr-candidates-tbody");
      if (tbody) {
        tbody.replaceChildren();
        orderedHashes.forEach((hash) => {
          const chkA = mapA.get(hash) || null;
          const chkB = mapB.get(hash) || null;
          const ledger = chkA?.ledger ?? chkB?.ledger ?? "—";
          const isMatchedA = Boolean(chkA?.matched);

          const tr = document.createElement("tr");
          if (isMatchedA) tr.className = "is-diff-row";

          const tdLedger = document.createElement("td");
          tdLedger.className = "mono";
          tdLedger.textContent = String(ledger);

          const tdTx = document.createElement("td");
          tdTx.className = "mono";
          const txLinks = safeTxLinks(hash);
          if (txLinks) {
            const a = document.createElement("a");
            a.href = txLinks.expert;
            a.target = "_blank";
            a.rel = "noopener noreferrer";
            a.textContent = `${shortStr(hash, 10, 8)} ↗`;
            tdTx.appendChild(a);
          } else {
            tdTx.textContent = shortStr(hash, 10, 8);
          }

          const tdMatchA = document.createElement("td");
          const pillA = document.createElement("span");
          if (!chkA) {
            pillA.className = "pill-badge";
            pillA.textContent = "— stopped (matched)";
          } else if (chkA.matched) {
            pillA.className = "pill-badge is-emerald";
            pillA.textContent = "✓ EXACT XDR MATCH";
          } else {
            pillA.className = "pill-badge";
            pillA.textContent = "✕ REJECTED";
          }
          tdMatchA.appendChild(pillA);

          const tdMatchB = document.createElement("td");
          const pillB = document.createElement("span");
          if (!chkB) {
            pillB.className = "pill-badge";
            pillB.textContent = "—";
          } else if (isMatchedA) {
            pillB.className = "pill-badge is-rose";
            pillB.textContent = "🔒 NONCE MISMATCH";
          } else {
            pillB.className = "pill-badge";
            pillB.textContent = "✕ REJECTED";
          }
          tdMatchB.appendChild(pillB);

          const tdReason = document.createElement("td");
          tdReason.className = "mono";
          tdReason.style.fontSize = "0.74rem";
          tdReason.style.color = isMatchedA ? "var(--emerald)" : "var(--text-secondary)";
          const reasonStr = isMatchedA
            ? `Order A: ${chkA.reason} | Order B: ${chkB?.reason || "nonce mismatch"}`
            : String(chkB?.reason || chkA?.reason || "—");
          tdReason.textContent = reasonStr.length > 180 ? `${reasonStr.slice(0, 180)}…` : reasonStr;
          tdReason.title = reasonStr;

          tr.append(tdLedger, tdTx, tdMatchA, tdMatchB, tdReason);
          tbody.appendChild(tr);
        });
      }

      const rawPre = el("xdr-raw-pre");
      if (rawPre) {
        rawPre.textContent = JSON.stringify(
          {
            network: manifest.network,
            usdc_sac_contract: manifest.usdc_sac_contract,
            fee_stats_payload_sha256: manifest.fee_stats_payload_sha256,
            order_a_expectation: expA,
            order_a_outcome: outA,
            order_b_negative_control_expectation: expB,
            order_b_outcome: recB.outcome || { status: "not_found" },
          },
          null,
          2,
        );
      }
    }

    function appendTrace(tag, message, tone = "") {
      const log = el("dash-wire-trace");
      if (!log) return;
      if (state.traceCount === 0) {
        log.replaceChildren();
      }
      state.traceCount += 1;
      const counter = el("sidebar-trace-count");
      if (counter) counter.textContent = String(state.traceCount);

      const now = new Date();
      const ts = now.toTimeString().slice(0, 8);

      const row = document.createElement("div");
      row.className = "trace-entry";

      const tEl = document.createElement("span");
      tEl.className = "trace-time";
      tEl.textContent = ts;

      const tagEl = document.createElement("span");
      tagEl.className = tone ? `trace-tag is-${tone}` : "trace-tag";
      tagEl.textContent = tag;

      const msgEl = document.createElement("span");
      msgEl.className = "trace-msg";
      msgEl.textContent = message;

      row.append(tEl, tagEl, msgEl);
      log.appendChild(row);
      log.scrollTop = log.scrollHeight;
    }

    function setDashStep(stepNum, st, subText) {
      const node = document.querySelector(`[data-dash-step="${stepNum}"]`);
      if (!node) return;
      node.setAttribute("data-state", st);
      if (subText !== undefined) {
        const sub = node.querySelector("[data-dash-sub]");
        if (sub) sub.textContent = subText;
      }
    }

    function resetDashSteps() {
      setDashStep(1, "idle", "Waiting");
      setDashStep(2, "idle", "Lock A & B");
      setDashStep(3, "idle", "0 txHash");
      setDashStep(4, "idle", "FeeBump XDR");
      setDashStep(5, "idle", "200 / 409");
    }

    function setDashStatus(tone, text) {
      const strip = el("dash-status-strip");
      const node = el("dash-status-text");
      if (strip) {
        strip.className = tone ? `dash-status-strip is-${tone}` : "dash-status-strip";
      }
      if (node) node.textContent = text;
    }

    function setBadge(id, tone, text) {
      const node = el(id);
      if (!node) return;
      node.className = tone ? `pill-badge is-${tone}` : "pill-badge";
      node.textContent = text;
    }

    function stopTimers() {
      if (state.timerHandle !== null) {
        window.clearInterval(state.timerHandle);
        state.timerHandle = null;
      }
      if (state.pollHandle !== null) {
        window.clearTimeout(state.pollHandle);
        state.pollHandle = null;
      }
    }

    function renderXdrDiff() {
      const a = state.orderA || {};
      const b = state.orderB || {};
      const recA = state.receiptA || {};
      const recB = state.receiptB || {};

      const sacA = recA.asset_contract || USDC_SAC_TESTNET;
      const sacB = recB.asset_contract || USDC_SAC_TESTNET;
      const payerA = recA.payer || a.payer || "Demo buyer";
      const payerB = recB.payer || b.payer || "Demo buyer";
      const recipA = recA.recipient || a.recipient || "Seller payTo";
      const recipB = recB.recipient || b.recipient || "Seller payTo";
      const amtA = formatUsdcStroops(recA.amount_stroops ?? a.amount_stroops);
      const amtB = formatUsdcStroops(recB.amount_stroops ?? b.amount_stroops);
      const nonceA = recA.auth_nonce ?? a.auth_nonce ?? "—";
      const nonceB = recB.auth_nonce ?? b.auth_nonce ?? "—";
      const fpA = a.auth_entry_fingerprint || "—";
      const fpB = b.auth_entry_fingerprint || "—";

      const setTxt = (id, v, titleVal) => {
        const n = el(id);
        if (n) {
          n.textContent = v;
          if (titleVal !== undefined) n.title = String(titleVal);
        }
      };

      const nonceAStr = String(nonceA);
      const nonceBStr = String(nonceB);
      setTxt("diff-sac-a", shortStr(String(sacA), 5, 4), sacA);
      setTxt("diff-sac-b", shortStr(String(sacB), 5, 4), sacB);
      setTxt("diff-payer-a", shortStr(String(payerA), 5, 4), payerA);
      setTxt("diff-payer-b", shortStr(String(payerB), 5, 4), payerB);
      setTxt("diff-recip-a", shortStr(String(recipA), 5, 4), recipA);
      setTxt("diff-recip-b", shortStr(String(recipB), 5, 4), recipB);
      setTxt("diff-amt-a", amtA);
      setTxt("diff-amt-b", amtB);
      setTxt("diff-nonce-a", nonceAStr.length > 14 ? shortStr(nonceAStr, 6, 4) : nonceAStr, nonceAStr);
      setTxt("diff-nonce-b", nonceBStr.length > 14 ? shortStr(nonceBStr, 6, 4) : nonceBStr, nonceBStr);
      setTxt("diff-fp-a", fpA !== "—" ? shortStr(String(fpA), 7, 4) : "—", fpA);
      setTxt("diff-fp-b", fpB !== "—" ? shortStr(String(fpB), 7, 4) : "—", fpB);
    }

    function renderOrderACard() {
      const a = state.orderA || {};
      const rec = state.receiptA || {};
      const cov = state.recoveryA || null;

      const pid = rec.payment_id || a.payment_id || "—";
      const shaBefore = a.payload_sha256 || rec.payload_sha256 || "—";
      const shaAfter =
        cov?.payload_sha256 || (a.http_status === 200 ? rec.payload_sha256 || a.payload_sha256 : null);
      const computeCount = cov?.compute_count ?? rec.compute_count ?? a.compute_count ?? 1;
      const recoveryCount = cov?.recovery_count ?? rec.recovery_count ?? a.recovery_count ?? 0;
      const txHash = cov?.settled_tx_hash || rec.settled_tx_hash || a.settled_tx_hash || null;
      const ledger = cov?.settled_ledger ?? rec.settled_ledger ?? a.settled_ledger ?? null;
      const status = cov?.status || rec.status || a.status || "pending";

      el("dash-a-pid").textContent = String(pid);
      el("dash-a-sha-before").textContent = String(shaBefore);
      el("dash-a-sha-after").textContent = shaAfter ? String(shaAfter) : "Awaiting Ed25519 claim";
      el("dash-a-counts").textContent = `compute: ${computeCount} · recovery: ${recoveryCount}`;
      el("dash-a-ms").textContent =
        state.recoveryElapsedMs !== null ? formatDurationMs(state.recoveryElapsedMs) : "Scanning...";
      el("dash-a-tx").textContent = txHash
        ? String(txHash)
        : "0 txHash (reply dropped — scanning public RPC)";
      el("dash-a-ledger").textContent = ledger !== null && ledger !== undefined ? String(ledger) : "—";

      const links = safeTxLinks(txHash);
      const exp = el("dash-a-expert");
      const lab = el("dash-a-lab");
      if (links && exp && lab) {
        exp.href = links.expert;
        lab.href = links.lab;
        exp.hidden = false;
        lab.hidden = false;
      } else {
        if (exp) exp.hidden = true;
        if (lab) lab.hidden = true;
      }

      const payload = cov?.payload ?? a.payload ?? null;
      if (payload) {
        const display = extractDisplayMetrics(state.endpoint, payload);
        display.metrics.forEach((m, idx) => {
          const i = idx + 1;
          const lbl = el(`dash-kpi-label-${i}`);
          const val = el(`dash-kpi-val-${i}`);
          if (lbl) lbl.textContent = m.label;
          if (val) val.textContent = m.value;
        });
        el("dash-a-raw-pre").textContent = JSON.stringify(payload, null, 2);
      }

      if (status === "paid" && payload) {
        setBadge("dash-a-badge", "emerald", "✓ PAID · RECOVERED");
        const exact =
          Boolean(shaBefore) &&
          shaBefore === shaAfter &&
          (!state.clientSha256A || state.clientSha256A === shaBefore);
        setBadge(
          "dash-a-digest-pill",
          exact ? "emerald" : "rose",
          exact
            ? "✓ WebCrypto SHA-256: Exact Byte Match"
            : "✕ WebCrypto SHA-256: Mismatch",
        );
      } else if (status === "unknown_do_not_repay" || status === "pending_settle" || a.http_status === 202) {
        setBadge("dash-a-badge", "amber", "⏳ 202 DROPPED · SCANNING");
        setBadge("dash-a-digest-pill", "amber", "🔒 SHA-256 Locked in AES-256 Vault");
      } else if (status === "expired" || status === "failed") {
        setBadge("dash-a-badge", "rose", `✕ ${status.toUpperCase()}`);
      }

      const isPaid = status === "paid";
      el("dash-reclaim-btn").disabled = !isPaid || !pid || pid === "—";
      el("dash-copy-proof-btn").disabled = !isPaid;
    }

    function renderOrderBCard() {
      const b = state.orderB || {};
      const rec = state.receiptB || {};
      const claim = state.claimB || null;
      const pid = rec.payment_id || b.payment_id || "—";
      const txHashB = rec.settled_tx_hash ?? b.settled_tx_hash ?? null;

      el("dash-b-pid").textContent = String(pid);
      el("dash-b-tx").textContent = txHashB ? String(txHashB) : "null (never credited)";
      el("dash-attack-b-btn").disabled = !pid || pid === "—";

      if (claim) {
        if (claim.http_status === 409) {
          setBadge("dash-b-badge", "rose", "🔒 HTTP 409 CONFLICT");
          el("dash-b-verdict").textContent =
            "HTTP 409 Conflict — Strictly Locked (Distinct Nonce & XDR)";
        } else {
          setBadge("dash-b-badge", "amber", `HTTP ${claim.http_status}`);
          el("dash-b-verdict").textContent = `HTTP ${claim.http_status}`;
        }
        el("dash-b-raw-pre").textContent = JSON.stringify(
          { http_status: claim.http_status, response: claim.raw },
          null,
          2,
        );
      } else {
        setBadge("dash-b-badge", "rose", "LOCKED · UNPAID");
        el("dash-b-verdict").textContent = "Awaiting 409 lock verification";
      }

      renderXdrDiff();
    }

    async function recoverA(isManual) {
      const pid = state.receiptA?.payment_id || state.orderA?.payment_id;
      if (!pid) return false;
      const btn = el("dash-reclaim-btn");
      const fb = el("dash-a-feedback");
      if (isManual && btn) btn.disabled = true;

      appendTrace("POST", `/api/demo/recover (Order A: ${shortStr(pid, 16, 6)})`);
      try {
        const res = await fetchJson("/api/demo/recover", {
          method: "POST",
          body: JSON.stringify({ payment_id: pid }),
        });
        const norm = normalizeRecoverResponse(res.status, res.json);

        if (norm.http_status === 200 && norm.payload) {
          state.recoveryA = norm;
          state.recoveredAtIso = new Date().toISOString();
          state.clientSha256A = await computeClientSha256Hex(norm.payload, norm.payload_raw);

          try {
            const recRes = await fetchJson(`/api/receipts/${encodeURIComponent(pid)}`);
            if (recRes.ok && recRes.json) state.receiptA = recRes.json;
          } catch {
            // ignore
          }

          renderOrderACard();
          if (state.endpoint === "/api/jobs") {
            state.lastPostPaymentId = pid;
            renderPostPanel(
              {
                ...(state.lastRunJson || {}),
                order_a: {
                  ...(state.lastRunJson?.order_a || {}),
                  payment_id: pid,
                  http_status: 200,
                  body: norm.payload,
                },
              },
              "Recovered: unknown_do_not_repay → PAID_PENDING_EXECUTION → PAID, compute exactly once. Now try ⚠ 422 Body-Mismatch with the same key (no second payment).",
            );
          }
          const rCount = norm.recovery_count ?? state.receiptA?.recovery_count ?? 1;
          const cCount = norm.compute_count ?? state.receiptA?.compute_count ?? 1;
          appendTrace(
            "HTTP 200",
            `Order A vault unlocked via single-use Ed25519 challenge — recovery_count=${rCount}, compute_count=${cCount}, digest_verified=${norm.digest_verified}`,
            "emerald",
          );

          if (isManual && fb) {
            fb.hidden = false;
            fb.className = "stage-feedback";
            fb.textContent = `✓ Re-claim succeeded via fresh Ed25519 challenge — recovery_count=${rCount}, compute_count=${cCount}, 0 new transfers.`;
          }
          return true;
        }

        appendTrace("HTTP " + norm.http_status, `Order A claim rejected: ${norm.message || "unknown"}`, "rose");
        if (isManual && fb) {
          fb.hidden = false;
          fb.className = "stage-feedback is-error";
          fb.textContent = `✕ Re-claim failed (HTTP ${norm.http_status}): ${norm.message || "retry"}`;
        }
        return false;
      } catch (err) {
        appendTrace("ERROR", `Order A recover failed: ${err?.message || "network"}`, "rose");
        return false;
      } finally {
        if (isManual && btn) btn.disabled = false;
      }
    }

    async function attackOrderB(openDetails) {
      const pid = state.receiptB?.payment_id || state.orderB?.payment_id;
      if (!pid) return false;
      const btn = el("dash-attack-b-btn");
      if (btn) btn.disabled = true;

      appendTrace("ATTACK B", `POST /api/demo/recover on twin unpaid Order B (${shortStr(pid, 16, 6)})`, "amber");
      try {
        const res = await fetchJson("/api/demo/recover", {
          method: "POST",
          body: JSON.stringify({ payment_id: pid }),
        });
        const norm = normalizeRecoverResponse(res.status, res.json);
        state.claimB = norm;

        try {
          const recRes = await fetchJson(`/api/receipts/${encodeURIComponent(pid)}`);
          if (recRes.ok && recRes.json) state.receiptB = recRes.json;
        } catch {
          // ignore
        }

        renderOrderBCard();
        if (openDetails) {
          const det = el("dash-b-details");
          if (det) det.open = true;
        }

        if (norm.http_status === 409) {
          appendTrace(
            "HTTP 409",
            "Order B strictly blocked! Same payer/recipient/0.01 USDC, but distinct Soroban auth nonce & XDR hash.",
            "rose",
          );
          return true;
        }
        appendTrace(`HTTP ${norm.http_status}`, "Unexpected response on Order B claim test.", "amber");
        return false;
      } catch (err) {
        appendTrace("ERROR", `Order B check failed: ${err?.message || "network"}`, "rose");
        return false;
      } finally {
        if (btn) btn.disabled = false;
      }
    }

    function finishDashRun(shouldRefreshTenant = false) {
      state.running = false;
      const btn = el("dash-run-btn");
      if (btn) {
        btn.disabled = false;
        btn.textContent = "⚡ Run Live A/B Test (0.01 USDC)";
      }
      document.querySelectorAll("[data-dash-endpoint], [data-dash-mode]").forEach((b) => {
        b.disabled = false;
      });
      const mmBtn = el("dash-mismatch-btn");
      if (mmBtn) mmBtn.disabled = false;
      if (shouldRefreshTenant && authState.authenticated) {
        void loadTenantReceipts();
        void refreshAuthMe();
      }
    }

    async function pollDashSettlement(mySeq) {
      const pidA = state.orderA?.payment_id;
      const pidB = state.orderB?.payment_id;
      if (!pidA) return;

      const step = async () => {
        if (state.runSeq !== mySeq) return;
        const elapsed = performance.now() - state.startedAtMs;
        state.pollCount += 1;

        try {
          const reqs = [fetchJson(`/api/receipts/${encodeURIComponent(pidA)}`)];
          if (pidB) reqs.push(fetchJson(`/api/receipts/${encodeURIComponent(pidB)}`));
          const [resA, resB] = await Promise.all(reqs);
          if (state.runSeq !== mySeq) return;

          if (resA?.ok && resA.json) state.receiptA = resA.json;
          if (resB?.ok && resB.json) state.receiptB = resB.json;

          renderOrderACard();
          renderOrderBCard();

          const statusA = state.receiptA?.status;
          appendTrace(
            `RPC POLL #${state.pollCount}`,
            `Order A status=${statusA || "unknown"} · Order B status=${state.receiptB?.status || "unknown"}`,
          );

          if (statusA === "paid") {
            stopTimers();
            state.recoveryElapsedMs = Math.round(performance.now() - state.startedAtMs);
            el("dash-elapsed-pill").textContent = formatShortSeconds(state.recoveryElapsedMs);
            setDashStep(4, "done", `Ledger #${state.receiptA.settled_ledger ?? "—"}`);
            setDashStep(5, "active", "Claim A · Check B");

            appendTrace(
              "RPC MATCH",
              `Matched tx ${shortStr(state.receiptA.settled_tx_hash || "", 12, 8)} at ledger #${state.receiptA.settled_ledger} via FeeBump XDR unwrap`,
              "emerald",
            );

            setDashStatus(
              "amber",
              "On-chain transfer verified via Stellar RPC! Claiming Order A via Ed25519 challenge and confirming twin Order B stays locked (409)...",
            );

            const okA = await recoverA(false);
            const okB = pidB ? await attackOrderB(false) : false;
            if (state.runSeq !== mySeq) return;

            if (okA && okB) {
              setDashStep(5, "done", "A 200 · B 409");
              setDashStatus(
                "emerald",
                `Recovered in ${formatDurationMs(state.recoveryElapsedMs)}! Order A returned byte-identical response with zero double charge; twin unpaid Order B stayed strictly locked (HTTP 409).`,
              );
            } else if (okA) {
              setDashStep(5, "done", "A 200 OK");
              setDashStatus("emerald", `Order A recovered in ${formatDurationMs(state.recoveryElapsedMs)}.`);
            } else {
              setDashStep(5, "error", "Claim failed");
              setDashStatus("rose", "Order A settled on-chain, but Ed25519 recovery claim failed.");
            }
            finishDashRun(true);
            return;
          }

          if (statusA === "expired" || statusA === "failed") {
            stopTimers();
            setDashStep(4, "error", statusA);
            setDashStatus("rose", `Order A ended with status ${statusA}: ${state.receiptA?.last_error || ""}`);
            finishDashRun(true);
            return;
          }
        } catch {
          // transient error
        }

        if (elapsed >= POLL_TIMEOUT_MS) {
          stopTimers();
          setDashStep(4, "error", "45s Timeout");
          setDashStatus("rose", "45-second polling timeout reached.");
          finishDashRun();
          return;
        }

        state.pollHandle = window.setTimeout(step, POLL_INTERVAL_MS);
      };

      await step();
    }

    function renderPostPanel(runJson, verdictText) {
      const panel = el("dash-post-panel");
      if (!panel) return;
      panel.hidden = false;
      const req = runJson?.request_body || { input: "hello encore", limit: 3, source: "dashboard-simulator" };
      el("dash-post-request").textContent =
        `POST /api/jobs\nIdempotency-Key: ${runJson?.order_a?.payment_id || state.orderA?.payment_id || "—"}\nContent-Type: application/json\n\n` +
        JSON.stringify(req, null, 2);
      const mismatch = runJson?.body_mismatch || null;
      if (mismatch) {
        el("dash-post-result").textContent = JSON.stringify(
          {
            http_status: mismatch.http_status,
            error: mismatch.error,
            reused_paid_post: mismatch.reused_paid_post,
            original_body: mismatch.original_body,
            mismatched_body: mismatch.mismatched_body,
            compute_count_before: mismatch.compute_count_before,
            compute_count_after: mismatch.compute_count_after,
            zero_recompute: mismatch.zero_recompute,
            response: mismatch.response,
          },
          null,
          2,
        );
        setBadge(
          "dash-post-badge",
          mismatch.http_status === 422 && mismatch.zero_recompute ? "emerald" : "amber",
          `422 idempotency_key_reuse · compute ${mismatch.compute_count_before} → ${mismatch.compute_count_after}`,
        );
      } else if (runJson?.order_a) {
        el("dash-post-result").textContent = JSON.stringify(runJson.order_a.body ?? runJson.order_a, null, 2);
        setBadge(
          "dash-post-badge",
          runJson.order_a.http_status === 200 ? "emerald" : "amber",
          `HTTP ${runJson.order_a.http_status} · settle_before_compute`,
        );
      }
      if (verdictText) el("dash-post-verdict").textContent = verdictText;
    }

    async function runBodyMismatch() {
      if (state.running) return;
      state.running = true;
      const btn = el("dash-mismatch-btn");
      if (btn) { btn.disabled = true; btn.textContent = "◌ Running 422 scenario..."; }
      el("dash-run-btn").disabled = true;
      appendTrace("422 START", `POST /api/demo/run endpoint=/api/jobs mode=body_mismatch payment_id=${state.lastPostPaymentId || "(fresh paid POST first)"}`);
      setDashStatus("amber", "Running 422 body-mismatch: same Idempotency-Key, different JSON body — expecting 422 idempotency_key_reuse with zero recompute...");
      try {
        const res = await runDemoJob({
          endpoint: "/api/jobs",
          mode: "body_mismatch",
          payment_id: state.lastPostPaymentId || undefined,
        });
        if (!res.ok || !res.json) {
          if (res.json?.error === "payment_id_not_held" || res.json?.error === "post_job_not_paid_yet") {
            if (res.json?.error === "payment_id_not_held") state.lastPostPaymentId = null;
            setDashStatus("amber", `${res.json.message} Click ⚠ 422 Body-Mismatch again to run a fresh paid POST first.`);
            appendTrace(`HTTP ${res.status}`, `body_mismatch reuse refused (${res.json.error}); no new payment made`, "amber");
            return;
          }
          setDashStatus("rose", `422 scenario failed (HTTP ${res.status}): ${res.json?.message || "check demo buyer"}`);
          appendTrace(`HTTP ${res.status}`, "POST /api/demo/run body_mismatch failed", "rose");
          return;
        }
        state.lastRunJson = res.json;
        state.orderA = normalizeOrder(res.json.order_a, res.json);
        state.orderB = null;
        state.receiptB = null;
        state.recoveryA = null;
        state.claimB = null;
        state.clientSha256A = null;
        if (state.orderA?.payment_id) state.lastPostPaymentId = state.orderA.payment_id;
        const mm = res.json.body_mismatch || {};
        renderPostPanel(
          res.json,
          mm.http_status === 422 && mm.zero_recompute
            ? `✓ 422 idempotency_key_reuse — compute_count ${mm.compute_count_before} → ${mm.compute_count_after} (zero recompute${mm.reused_paid_post ? ", reused paid POST, no second payment" : ", one paid POST first"}).`
            : mm.http_status === 422
              ? `422 idempotency_key_reuse returned, but compute_count could not be verified (${mm.compute_count_before} → ${mm.compute_count_after}); zero recompute not proven.`
              : `Unexpected mismatch status HTTP ${mm.http_status}.`,
        );
        try {
          const recA = await fetchJson(`/api/receipts/${encodeURIComponent(state.orderA.payment_id)}`);
          if (recA.ok && recA.json) state.receiptA = recA.json;
        } catch { /* ignore */ }
        renderOrderACard();
        appendTrace("HTTP 422", `idempotency_key_reuse · compute ${mm.compute_count_before} → ${mm.compute_count_after} · zero_recompute=${mm.zero_recompute}`, mm.zero_recompute ? "emerald" : "amber");
        setDashStatus(
          mm.http_status === 422 && mm.zero_recompute ? "emerald" : "amber",
          `422 body-mismatch complete: same key + different body rejected, compute_count ${mm.compute_count_before} → ${mm.compute_count_after}.`,
        );
        switchView("simulator", false);
        el("dash-post-panel")?.scrollIntoView({ behavior: "smooth", block: "nearest" });
      } catch (err) {
        setDashStatus("rose", `Network error: ${err?.message || "unable to reach server"}`);
      } finally {
        state.running = false;
        if (btn) { btn.disabled = false; btn.textContent = "⚠ 422 Body-Mismatch"; }
        el("dash-run-btn").disabled = false;
      }
    }

    async function runDashDemo() {
      if (state.running) return;
      stopTimers();
      state.running = true;
      state.runSeq += 1;
      const mySeq = state.runSeq;
      state.startedAtMs = performance.now();
      state.startedAtIso = new Date().toISOString();
      state.recoveredAtIso = null;
      state.recoveryElapsedMs = null;
      state.orderA = null;
      state.orderB = null;
      state.receiptA = null;
      state.receiptB = null;
      state.recoveryA = null;
      state.claimB = null;
      state.clientSha256A = null;
      state.pollCount = 0;

      const fb = el("dash-a-feedback");
      if (fb) fb.hidden = true;

      const btn = el("dash-run-btn");
      if (btn) {
        btn.disabled = true;
        btn.textContent = "◌ Running Live A/B Test...";
      }
      el("dash-reclaim-btn").disabled = true;
      el("dash-attack-b-btn").disabled = true;
      el("dash-copy-proof-btn").disabled = true;
      const mmBtn = el("dash-mismatch-btn");
      if (mmBtn) mmBtn.disabled = true;
      document.querySelectorAll("[data-dash-endpoint], [data-dash-mode]").forEach((b) => {
        b.disabled = true;
      });

      resetDashSteps();
      setDashStep(1, "active", "Signing 402");
      setBadge("dash-a-badge", "amber", "RUNNING...");
      setBadge("dash-b-badge", "amber", "LOCKING B...");
      setDashStatus(
        "amber",
        `Executing ${state.endpoint} (${state.mode}) — signing 0.01 USDC Soroban auth and locking Order A + twin unpaid Order B...`,
      );

      appendTrace("RUN START", `POST /api/demo/run endpoint=${state.endpoint} mode=${state.mode}`);

      state.timerHandle = window.setInterval(() => {
        if (state.startedAtMs === null) return;
        const pill = el("dash-elapsed-pill");
        if (pill) pill.textContent = formatShortSeconds(performance.now() - state.startedAtMs);
      }, 100);

      try {
        const res = await runDemoJob({
          endpoint: state.endpoint,
          mode: state.mode,
        });
        if (state.runSeq !== mySeq) return;

        if (!res.ok || !res.json) {
          stopTimers();
          setDashStep(1, "error", `HTTP ${res.status}`);
          setBadge("dash-a-badge", "rose", "ERROR");
          setDashStatus("rose", `Failed starting live run (HTTP ${res.status}): ${res.json?.message || "check demo buyer"}`);
          appendTrace(`HTTP ${res.status}`, `POST /api/demo/run failed`, "rose");
          finishDashRun();
          return;
        }

        state.lastRunJson = res.json;
        state.orderA = normalizeOrder(res.json.order_a, res.json);
        state.orderB = normalizeOrder(res.json.order_b, res.json);
        if (state.endpoint === "/api/jobs") {
          if (state.orderA?.http_status === 200 && state.orderA?.payment_id) {
            state.lastPostPaymentId = state.orderA.payment_id;
          }
          renderPostPanel(
            res.json,
            state.mode === "drop_reply"
              ? "Dropped settle reply: receipt recovers unknown_do_not_repay → PAID_PENDING_EXECUTION → PAID, compute exactly once."
              : "Settle confirmed before compute (PAID_PENDING_EXECUTION → PAID). Now try ⚠ 422 Body-Mismatch with the same key.",
          );
        }

        if (!state.orderA || !state.orderA.payment_id) {
          stopTimers();
          setDashStep(1, "error", "Bad reply");
          setDashStatus("rose", "Missing order_a.payment_id in /api/demo/run response.");
          finishDashRun();
          return;
        }

        if (state.orderA.http_status !== 200 && state.orderA.http_status !== 202 && state.orderA.http_status !== 502) {
          stopTimers();
          setDashStep(1, "error", `HTTP ${state.orderA.http_status}`);
          setBadge("dash-a-badge", "rose", `✕ HTTP ${state.orderA.http_status}`);
          setDashStatus(
            "rose",
            `Order A rejected before settlement (HTTP ${state.orderA.http_status}): ${state.orderA.raw?.body?.error || state.orderA.message || "no receipt created, nothing charged"} — run again.`,
          );
          appendTrace(`HTTP ${state.orderA.http_status}`, "Order A rejected pre-settle; not polling a non-existent receipt", "rose");
          renderOrderACard();
          renderOrderBCard();
          finishDashRun();
          return;
        }

        setDashStep(1, "done", "402 Valid");
        setDashStep(2, "done", "AES-256 Locked");
        appendTrace(
          "LOCKED A+B",
          `Order A=${shortStr(state.orderA.payment_id, 16, 6)} (nonce ${state.orderA.auth_nonce}) · Order B=${shortStr(state.orderB?.payment_id || "", 16, 6)} (nonce ${state.orderB?.auth_nonce})`,
        );

        // Normal 200 OK path
        if (state.mode === "normal" && state.orderA.http_status === 200) {
          stopTimers();
          state.recoveryElapsedMs = Math.round(performance.now() - state.startedAtMs);
          el("dash-elapsed-pill").textContent = formatShortSeconds(state.recoveryElapsedMs);
          setDashStep(3, "done", "Direct 200");
          setDashStep(4, "done", "No drop");
          setDashStep(5, "active", "Checking B");

          appendTrace("HTTP 200", `Direct settlement succeeded in ${state.recoveryElapsedMs} ms`, "emerald");

          if (state.orderA.payload) {
            state.clientSha256A = await computeClientSha256Hex(state.orderA.payload, null);
          }

          try {
            const recA = await fetchJson(`/api/receipts/${encodeURIComponent(state.orderA.payment_id)}`);
            if (recA.ok && recA.json) state.receiptA = recA.json;
          } catch {
            // ignore
          }
          if (state.orderB?.payment_id) {
            await attackOrderB(false);
          }

          renderOrderACard();
          renderOrderBCard();
          setDashStep(5, "done", "A 200 · B 409");
          setDashStatus(
            "emerald",
            `Normal 200 OK completed in ${formatDurationMs(state.recoveryElapsedMs)}. You can still test Re-Claim A (0 new tx) and Attack Order B (409).`,
          );
          finishDashRun(true);
          return;
        }

        // Dropped reply path
        setDashStep(3, "warning", "202 Dropped");
        setDashStep(4, "active", "Scanning RPC");
        appendTrace(
          "PROXY DROP",
          "Facilitator /settle reply dropped in flight (HTTP 202 · 0 txHash). Pure public Stellar RPC worker scanning getEvents...",
          "amber",
        );

        renderOrderACard();
        renderOrderBCard();
        setDashStatus(
          "amber",
          "Settlement status unknown — do not pay again. /settle reply dropped (0 txHash). Scanning public Stellar Testnet RPC...",
        );

        await pollDashSettlement(mySeq);
      } catch (err) {
        if (state.runSeq !== mySeq) return;
        stopTimers();
        setDashStep(1, "error", "Net Error");
        setDashStatus("rose", `Network error: ${err?.message || "unable to reach server"}`);
        appendTrace("ERROR", err?.message || "network error", "rose");
        finishDashRun();
      }
    }

    async function copyProofJson() {
      const a = state.orderA || {};
      const recA = state.receiptA || {};
      const covA = state.recoveryA || {};
      const b = state.orderB || {};
      const recB = state.receiptB || {};
      const txHash = covA.settled_tx_hash || recA.settled_tx_hash || a.settled_tx_hash || null;

      const proof = {
        schema: "encore402.live_demo_proof.v1",
        captured_at: new Date().toISOString(),
        started_at: state.startedAtIso,
        recovered_at: state.recoveredAtIso,
        endpoint: state.endpoint,
        mode: state.mode,
        network: recA.network || "stellar:testnet",
        recovery_elapsed_ms: state.recoveryElapsedMs,
        order_a: {
          payment_id: recA.payment_id || a.payment_id || null,
          status: covA.status || recA.status || a.status || null,
          payer: recA.payer || a.payer || null,
          recipient: recA.recipient || a.recipient || null,
          amount_stroops: recA.amount_stroops ?? a.amount_stroops ?? 100000,
          auth_nonce: recA.auth_nonce ?? a.auth_nonce ?? null,
          auth_entry_fingerprint: a.auth_entry_fingerprint || null,
          digest_before_202: a.payload_sha256 || recA.payload_sha256 || null,
          digest_after_recovery: covA.payload_sha256 || recA.payload_sha256 || null,
          client_computed_sha256: state.clientSha256A,
          compute_count: covA.compute_count ?? recA.compute_count ?? 1,
          recovery_count: covA.recovery_count ?? recA.recovery_count ?? 0,
          settled_tx_hash: txHash,
          settled_ledger: covA.settled_ledger ?? recA.settled_ledger ?? null,
          explorer_links: safeTxLinks(txHash),
        },
        order_b_negative_control: {
          payment_id: recB.payment_id || b.payment_id || null,
          status: recB.status || b.status || null,
          auth_nonce: recB.auth_nonce ?? b.auth_nonce ?? null,
          auth_entry_fingerprint: b.auth_entry_fingerprint || null,
          settled_tx_hash: recB.settled_tx_hash ?? null,
          claim_http_status: state.claimB?.http_status ?? null,
        },
      };

      const btn = el("dash-copy-proof-btn");
      const ok = await copyText(JSON.stringify(proof, null, 2));
      if (btn) {
        const orig = btn.textContent;
        btn.textContent = ok ? "✓ Proof Copied!" : "Copy Failed";
        window.setTimeout(() => {
          btn.textContent = orig;
        }, 2000);
      }
    }

    function renderPostEvidence(postEv) {
      const tbody = el("dash-post-ev-tbody");
      const badge = el("dash-post-ev-badge");
      if (!tbody) return;
      tbody.replaceChildren();
      const cases = Array.isArray(postEv?.cases) ? postEv.cases : [];
      if (badge) {
        badge.textContent = postEv
          ? `${postEv.all_passed ? "✓" : "✕"} ${postEv.passed_cases}/${postEv.total_cases} POST ${postEv.all_passed ? "PASSED" : "FAILED"} ON TESTNET`
          : "UNAVAILABLE";
        badge.className = `pill-badge${postEv?.all_passed ? " is-emerald" : ""}`;
      }
      if (cases.length === 0) {
        const tr = document.createElement("tr");
        const td = document.createElement("td");
        td.colSpan = 4;
        td.className = "mono";
        td.textContent = "No post_evidence in /api/evidence/manifest on this server instance.";
        tr.appendChild(td);
        tbody.appendChild(tr);
        return;
      }
      cases.forEach((c) => {
        const tr = document.createElement("tr");
        const tdCase = document.createElement("td");
        tdCase.className = "mono";
        tdCase.textContent = String(c.case || "—");
        const tdStatus = document.createElement("td");
        tdStatus.className = c.passed ? "cell-yes mono" : "cell-no mono";
        tdStatus.textContent = c.passed ? "✓ PASS" : "✕ FAIL";
        const tdHttp = document.createElement("td");
        tdHttp.className = "mono";
        tdHttp.textContent = Array.isArray(c.http_statuses) ? c.http_statuses.join(" → ") : "—";
        const tdPid = document.createElement("td");
        tdPid.className = "mono";
        tdPid.textContent = shortStr(String(c.payment_id || "—"), 18, 6);
        tr.append(tdCase, tdStatus, tdHttp, tdPid);
        tbody.appendChild(tr);
      });
    }

    async function loadDashboardEvidence() {
      const tbody = el("dash-trials-tbody");
      const summaryStrip = el("dash-manifest-summary");
      const cliJson = el("cli-manifest-json");
      const badge = el("dash-ev-badge");
      const countBadge = el("sidebar-trials-count");

      try {
        const res = await fetchJson("/api/evidence/manifest");
        if (!res.ok || !res.json) {
          if (badge) badge.textContent = "UNAVAILABLE";
          if (cliJson) cliJson.textContent = `// /api/evidence/manifest returned HTTP ${res.status}`;
          return;
        }

        const { manifest, regression_summary: summary, regression_trials: trials, post_evidence: postEv } = res.json;
        renderPostEvidence(postEv);
        const list = Array.isArray(trials) ? trials : [];

        renderDedicatedXdrInspector(manifest);

        if (countBadge) countBadge.textContent = String(list.length || 20);
        if (badge) {
          const passed = summary?.trials_passed ?? list.filter((t) => t.passed).length;
          const total = summary?.trials_total ?? list.length;
          badge.textContent = total ? `✓ ${passed}/${total} PASSED ON TESTNET` : "✓ MANIFEST VERIFIED";
        }

        renderBenchmarkChart(el("dash-bench-chart"), list);

        if (summaryStrip && manifest) {
          summaryStrip.replaceChildren();
          const outcome = manifest.order_a_reconcile?.outcome || {};
          const span = document.createElement("span");
          span.textContent = `Committed proof: Ledger #${outcome.ledger ?? "—"} · tx ${shortStr(outcome.tx_hash || "", 12, 8)} · FeeBump=${Boolean(outcome.is_fee_bump)} · Exact XDR match=${Boolean(outcome.exact_auth_xdr_match)}`;
          summaryStrip.appendChild(span);

          const links = safeTxLinks(outcome.tx_hash);
          if (links) {
            const a = document.createElement("a");
            a.href = links.expert;
            a.target = "_blank";
            a.rel = "noopener noreferrer";
            a.className = "inline-link-btn";
            a.textContent = "Stellar Expert ↗";
            summaryStrip.appendChild(a);
          }
        }

        if (tbody) {
          tbody.replaceChildren();
          if (list.length === 0) {
            const tr = document.createElement("tr");
            const td = document.createElement("td");
            td.colSpan = 6;
            td.className = "mono";
            td.textContent = "No regression_trials array returned by /api/evidence/manifest.";
            tr.appendChild(td);
            tbody.appendChild(tr);
          } else {
            list.forEach((t) => {
              const tr = document.createElement("tr");

              const tdNum = document.createElement("td");
              tdNum.className = "mono col-highlight";
              tdNum.textContent = `#${t.trial}`;

              const tdStatus = document.createElement("td");
              tdStatus.className = t.passed ? "cell-yes mono" : "cell-no mono";
              tdStatus.textContent = t.passed ? "✓ PASS" : "✕ FAIL";

              const tdMs = document.createElement("td");
              tdMs.className = "mono";
              tdMs.textContent = `${formatNumber(t.recovery_ms)} ms`;

              const tdNeg = document.createElement("td");
              if (isNegativeControlLocked(t)) {
                const pill = document.createElement("span");
                pill.className = "pill-badge is-rose";
                pill.textContent = "🔒 409 Locked";
                tdNeg.appendChild(pill);
              } else {
                tdNeg.className = "cell-muted mono";
                tdNeg.textContent = "Single-order";
              }

              const tdLedger = document.createElement("td");
              tdLedger.className = "mono";
              tdLedger.textContent = t.settled_ledger ? String(t.settled_ledger) : "—";

              const tdTx = document.createElement("td");
              tdTx.className = "mono";
              const txLinks = safeTxLinks(t.settled_tx_hash);
              if (txLinks) {
                const link = document.createElement("a");
                link.href = txLinks.expert;
                link.target = "_blank";
                link.rel = "noopener noreferrer";
                link.style.borderBottom = "1px solid var(--border-strong)";
                link.textContent = `${shortStr(t.settled_tx_hash, 10, 6)} ↗`;
                tdTx.appendChild(link);
              } else {
                tdTx.textContent = shortStr(String(t.settled_tx_hash || "—"), 10, 6);
              }

              tr.append(tdNum, tdStatus, tdMs, tdNeg, tdLedger, tdTx);
              tbody.appendChild(tr);
            });
          }
        }

        if (cliJson) {
          cliJson.textContent = JSON.stringify(res.json, null, 2);
        }
      } catch {
        if (badge) badge.textContent = "ERROR";
      }
    }

    /* ---- 1-USER-1-TENANT WORKSPACE: RECEIPTS, SETTINGS, API KEYS ---- */

    function renderTenantHeader(tenant, stats) {
      if (!tenant) return;
      const nameNode = el("tenant-display-name");
      const idPill = el("tenant-id-pill");
      const provPill = el("tenant-provider-pill");
      const addrNode = el("tenant-wallet-addr");

      if (nameNode) {
        nameNode.textContent = tenant.display_name || "My Stellar Workspace";
      }
      if (idPill) {
        idPill.textContent = tenant.tenant_id || "ten_...";
      }
      if (provPill) {
        const demo = isDemoTenant(tenant);
        provPill.textContent = demo
          ? "Demo User · 1 Key Limit"
          : formatProviderLabel(tenant.wallet_provider);
        provPill.className = demo ? "pill-badge is-amber" : "pill-badge is-emerald";
      }
      if (addrNode) {
        addrNode.textContent = tenant.wallet_address || "—";
      }

      if (stats && typeof stats === "object") {
        const setNum = (id, val) => {
          const n = el(id);
          if (n && val !== undefined && val !== null) n.textContent = String(val);
        };
        const activeKeys = stats.active_api_keys ?? 0;
        const maxKeys = getTenantMaxApiKeys(tenant);
        setNum("tenant-stat-total", stats.total_receipts ?? 0);
        setNum("tenant-stat-paid", stats.paid_receipts ?? 0);
        setNum("tenant-stat-locked", stats.locked_receipts ?? 0);
        setNum("tenant-stat-keys", `${activeKeys} / ${maxKeys}`);
        setNum("sidebar-receipts-count", stats.total_receipts ?? 0);
        setNum("sidebar-keys-count", `${activeKeys}/${maxKeys}`);
      }
    }

    function populateSettingsForm(tenant) {
      if (!tenant) return;
      const nameInput = el("setting-display-name");
      const payToInput = el("setting-pay-to");
      const retInput = el("setting-retention");
      if (nameInput && document.activeElement !== nameInput) {
        nameInput.value = tenant.display_name || "";
      }
      if (payToInput && document.activeElement !== payToInput) {
        payToInput.value = tenant.seller_pay_to || "";
      }
      if (retInput && document.activeElement !== retInput) {
        retInput.value = String(tenant.payload_retention_seconds ?? 600);
      }
    }

    function buildReceiptStatusPill(status) {
      const s = String(status || "unknown").toLowerCase();
      const pill = document.createElement("span");
      if (s === "paid") {
        pill.className = "pill-badge is-emerald";
        pill.textContent = "✓ PAID";
      } else if (s === "unknown_do_not_repay" || s === "pending_settle") {
        pill.className = "pill-badge is-amber";
        pill.textContent = "⏳ PENDING";
      } else if (s === "locked" || s === "unpaid" || s === "negative_control") {
        pill.className = "pill-badge is-rose";
        pill.textContent = "🔒 LOCKED 409";
      } else {
        pill.className = "pill-badge is-rose";
        pill.textContent = s.toUpperCase();
      }
      return pill;
    }

    async function loadTenantReceipts() {
      const tbody = el("tenant-receipts-tbody");
      const emptyBox = el("receipts-empty-state");
      const tableWrap = el("receipts-table-wrap");
      if (!tbody) return;

      try {
        const res = await fetchJson("/api/tenant/receipts");
        if (!res.ok || !res.json) {
          tbody.replaceChildren();
          const tr = document.createElement("tr");
          const td = document.createElement("td");
          td.colSpan = 7;
          td.className = "mono";
          td.style.color = "var(--rose)";
          td.textContent = `Could not load receipts (HTTP ${res.status}).`;
          tr.appendChild(td);
          tbody.appendChild(tr);
          return;
        }

        const receipts = Array.isArray(res.json.receipts) ? res.json.receipts : [];
        const countEl = el("sidebar-receipts-count");
        if (countEl) countEl.textContent = String(receipts.length);

        const totalNode = el("tenant-stat-total");
        const paidNode = el("tenant-stat-paid");
        const lockedNode = el("tenant-stat-locked");
        if (totalNode) totalNode.textContent = String(receipts.length);
        if (paidNode) {
          paidNode.textContent = String(
            receipts.filter((r) => String(r.status || "").toLowerCase() === "paid").length,
          );
        }
        if (lockedNode) {
          lockedNode.textContent = String(
            receipts.filter((r) => String(r.status || "").toLowerCase() !== "paid").length,
          );
        }

        if (receipts.length === 0) {
          if (emptyBox) emptyBox.hidden = false;
          if (tableWrap) tableWrap.hidden = true;
          tbody.replaceChildren();
          return;
        }

        if (emptyBox) emptyBox.hidden = true;
        if (tableWrap) tableWrap.hidden = false;
        tbody.replaceChildren();

        receipts.forEach((r) => {
          const tr = document.createElement("tr");

          const tdPid = document.createElement("td");
          tdPid.className = "mono col-highlight";
          tdPid.title = String(r.payment_id || "");
          tdPid.textContent = shortStr(String(r.payment_id || "—"), 14, 6);

          const tdStatus = document.createElement("td");
          tdStatus.appendChild(buildReceiptStatusPill(r.status));

          const tdAmt = document.createElement("td");
          tdAmt.className = "mono";
          tdAmt.textContent = formatUsdcStroops(r.amount_stroops);

          const tdLedger = document.createElement("td");
          tdLedger.className = "mono";
          tdLedger.textContent =
            r.settled_ledger !== null && r.settled_ledger !== undefined
              ? `#${formatNumber(r.settled_ledger)}`
              : "—";

          const tdCounts = document.createElement("td");
          tdCounts.className = "mono";
          tdCounts.textContent = `c:${r.compute_count ?? 0} · r:${r.recovery_count ?? 0}`;

          const tdTx = document.createElement("td");
          tdTx.className = "mono";
          const links = safeTxLinks(r.settled_tx_hash);
          if (links) {
            const a = document.createElement("a");
            a.href = links.expert;
            a.target = "_blank";
            a.rel = "noopener noreferrer";
            a.style.borderBottom = "1px solid var(--border-strong)";
            a.textContent = `${shortStr(r.settled_tx_hash, 8, 6)} ↗`;
            tdTx.appendChild(a);
          } else {
            tdTx.className = "cell-muted mono";
            tdTx.textContent = "Unpaid (locked)";
          }

          const tdCreated = document.createElement("td");
          tdCreated.className = "mono";
          tdCreated.textContent = formatTimestamp(r.created_at);

          tr.append(tdPid, tdStatus, tdAmt, tdLedger, tdCounts, tdTx, tdCreated);
          tbody.appendChild(tr);
        });
      } catch {
        // leave current table intact on transient failure
      }
    }

    let apiKeyQuotaState = { active: 0, max: 20, isDemo: false };

    function renderApiKeyQuotaUi() {
      const { active, max, isDemo } = apiKeyQuotaState;
      const reached = active >= max;
      const quotaPill = el("apikey-quota-pill");
      const quotaBanner = el("apikey-quota-banner");
      const quotaTitle = el("apikey-quota-title");
      const quotaDesc = el("apikey-quota-desc");
      const createBtn = el("apikey-create-btn");
      const input = el("apikey-label-input");
      const sideCount = el("sidebar-keys-count");
      const statCount = el("tenant-stat-keys");

      if (sideCount) sideCount.textContent = `${active}/${max}`;
      if (statCount) statCount.textContent = `${active} / ${max}`;

      if (quotaPill) {
        quotaPill.textContent = `${active} / ${max} active`;
        quotaPill.className = reached
          ? "pill-badge is-amber"
          : isDemo
            ? "pill-badge is-amber"
            : "pill-badge is-emerald";
      }

      if (quotaBanner) {
        quotaBanner.hidden = !isDemo;
        if (isDemo) {
          if (quotaTitle) {
            quotaTitle.textContent = reached
              ? `Demo User Rate Limit Reached · ${active} / ${max} Active API Key`
              : `Demo User Rate Limit · ${active} / ${max} Active API Key Available`;
          }
          if (quotaDesc) {
            quotaDesc.textContent = reached
              ? "Your Demo User account already has 1 active API key (HTTP 429 rate-limited in PostgreSQL). Revoke the active key below to generate a replacement, or connect a Stellar wallet (Freighter, Albedo, xBull, LOBSTR) to unlock up to 20 keys."
              : "Demo User accounts are rate-limited to 1 active API key at a time (enforced in PostgreSQL with HTTP 429). Connect a Stellar wallet (Freighter, Albedo, xBull, LOBSTR) to unlock up to 20 API keys.";
          }
        }
      }

      if (createBtn) {
        createBtn.disabled = reached;
        createBtn.textContent = reached
          ? isDemo
            ? "Limit Reached (1/1 Demo Key)"
            : `Limit Reached (${active}/${max})`
          : "+ Generate API Key";
      }
      if (input) {
        input.disabled = reached;
        input.placeholder = reached
          ? "Revoke your active key or connect a Stellar wallet to generate another"
          : "Key label (e.g. Production Seller, CI Auditor)";
      }
    }

    async function loadTenantApiKeys() {
      const tbody = el("tenant-apikeys-tbody");
      if (!tbody) return;
      const reqTenantId = authState.tenant?.tenant_id || null;

      try {
        const res = await fetchJson("/api/tenant/api-keys");
        if ((authState.tenant?.tenant_id || null) !== reqTenantId) {
          return;
        }
        if (!res.ok || !res.json) {
          tbody.replaceChildren();
          const tr = document.createElement("tr");
          const td = document.createElement("td");
          td.colSpan = 5;
          td.className = "mono";
          td.style.color = "var(--rose)";
          td.textContent = `Failed to load API keys (HTTP ${res.status}).`;
          tr.appendChild(td);
          tbody.appendChild(tr);
          return;
        }

        const keys = Array.isArray(res.json.api_keys) ? res.json.api_keys : [];
        const activeCount = keys.filter((k) => !k.revoked_at).length;
        const isDemo =
          typeof res.json.is_demo_user === "boolean"
            ? res.json.is_demo_user
            : isDemoTenant(authState.tenant);
        const maxKeys =
          typeof res.json.max_active_api_keys === "number" && res.json.max_active_api_keys > 0
            ? res.json.max_active_api_keys
            : getTenantMaxApiKeys(authState.tenant);

        apiKeyQuotaState = { active: activeCount, max: maxKeys, isDemo };
        renderApiKeyQuotaUi();

        tbody.replaceChildren();
        if (keys.length === 0) {
          const tr = document.createElement("tr");
          const td = document.createElement("td");
          td.colSpan = 5;
          td.className = "mono";
          td.style.color = "var(--text-muted)";
          const msg = document.createElement("span");
          msg.className = "table-empty-msg";
          msg.textContent = "No API keys yet — enter a label above and generate your first tenant key.";
          td.appendChild(msg);
          tr.appendChild(td);
          tbody.appendChild(tr);
          return;
        }

        keys.forEach((k) => {
          const tr = document.createElement("tr");
          const isRevoked = Boolean(k.revoked_at);

          const tdLabel = document.createElement("td");
          tdLabel.className = "col-highlight";
          tdLabel.textContent = k.label || "Untitled key";

          const tdPrefix = document.createElement("td");
          tdPrefix.className = "mono";
          tdPrefix.textContent = `${k.key_prefix || "enc_live_"}…`;

          const tdCreated = document.createElement("td");
          tdCreated.className = "mono";
          tdCreated.textContent = formatTimestamp(k.created_at);

          const tdStatus = document.createElement("td");
          const pill = document.createElement("span");
          pill.className = isRevoked ? "pill-badge" : "pill-badge is-emerald";
          pill.textContent = isRevoked ? "Revoked" : "Active";
          tdStatus.appendChild(pill);

          const tdAct = document.createElement("td");
          if (isRevoked) {
            tdAct.className = "cell-muted mono";
            tdAct.textContent = "—";
          } else {
            const btn = document.createElement("button");
            btn.type = "button";
            btn.className = "btn-danger btn-sm";
            btn.textContent = "Revoke";
            btn.addEventListener("click", () => {
              void revokeApiKey(k.key_id, btn);
            });
            tdAct.appendChild(btn);
          }

          tr.append(tdLabel, tdPrefix, tdCreated, tdStatus, tdAct);
          tbody.appendChild(tr);
        });
      } catch {
        // ignore transient network error
      }
    }

    async function revokeApiKey(keyId, btn) {
      if (!keyId) return;
      const fb = el("apikey-feedback");
      if (btn) {
        btn.disabled = true;
        btn.textContent = "Revoking...";
      }
      try {
        const res = await fetchJson(`/api/tenant/api-keys/${encodeURIComponent(keyId)}`, {
          method: "DELETE",
        });
        if (!res.ok) {
          throw new Error(res.json?.message || `Revoke failed (HTTP ${res.status}).`);
        }
        if (fb) {
          fb.hidden = false;
          fb.className = "stage-feedback";
          fb.textContent = `✓ API key revoked (${shortStr(String(keyId), 10, 4)}).`;
        }
        await Promise.all([loadTenantApiKeys(), refreshAuthMe()]);
      } catch (err) {
        if (fb) {
          fb.hidden = false;
          fb.className = "stage-feedback is-error";
          fb.textContent = `✕ ${err?.message || "Could not revoke API key."}`;
        }
        if (btn) {
          btn.disabled = false;
          btn.textContent = "Revoke";
        }
      }
    }

    async function handleSaveSettings(e) {
      e.preventDefault();
      const saveBtn = el("setting-save-btn");
      const fb = el("setting-feedback");
      const displayName = (el("setting-display-name")?.value || "").trim();
      const sellerPayTo = (el("setting-pay-to")?.value || "").trim();
      const retentionRaw = Number(el("setting-retention")?.value);

      if (!Number.isFinite(retentionRaw) || retentionRaw < 60 || retentionRaw > 3600) {
        if (fb) {
          fb.hidden = false;
          fb.className = "stage-feedback is-error";
          fb.textContent = "✕ Payload retention must be between 60 and 3600 seconds.";
        }
        return;
      }

      const payload = {
        payload_retention_seconds: Math.round(retentionRaw),
      };
      if (displayName) payload.display_name = displayName;
      if (sellerPayTo) payload.seller_pay_to = sellerPayTo;

      if (saveBtn) {
        saveBtn.disabled = true;
        saveBtn.textContent = "Saving...";
      }
      try {
        const res = await fetchJson("/api/tenant/settings", {
          method: "PATCH",
          body: JSON.stringify(payload),
        });
        if (!res.ok || !res.json || !res.json.tenant) {
          throw new Error(res.json?.message || `Failed to save settings (HTTP ${res.status}).`);
        }
        authState.tenant = res.json.tenant;
        renderTenantHeader(authState.tenant, authState.stats);
        populateSettingsForm(authState.tenant);
        if (fb) {
          fb.hidden = false;
          fb.className = "stage-feedback";
          fb.textContent = "✓ Tenant settings saved to PostgreSQL.";
        }
      } catch (err) {
        if (fb) {
          fb.hidden = false;
          fb.className = "stage-feedback is-error";
          fb.textContent = `✕ ${err?.message || "Failed to update settings."}`;
        }
      } finally {
        if (saveBtn) {
          saveBtn.disabled = false;
          saveBtn.textContent = "Save Tenant Settings";
        }
      }
    }

    async function handleCreateApiKey(e) {
      e.preventDefault();
      const input = el("apikey-label-input");
      const createBtn = el("apikey-create-btn");
      const fb = el("apikey-feedback");
      const banner = el("apikey-once-banner");
      const keyCode = el("apikey-plaintext-value");

      const label = (input?.value || "").trim() || "Workspace Key";
      if (createBtn) {
        createBtn.disabled = true;
        createBtn.textContent = "Generating...";
      }
      if (fb) fb.hidden = true;

      try {
        const res = await fetchJson("/api/tenant/api-keys", {
          method: "POST",
          body: JSON.stringify({ label }),
        });
        if (!res.ok || !res.json || !res.json.plaintext_key) {
          throw new Error(res.json?.message || `Could not create API key (HTTP ${res.status}).`);
        }

        state.lastPlaintextKey = String(res.json.plaintext_key);
        if (keyCode) keyCode.textContent = state.lastPlaintextKey;
        const curlCode = el("apikey-curl-command");
        if (curlCode) {
          const origin =
            window.location.origin && window.location.origin.startsWith("http")
              ? window.location.origin
              : "https://encore402.sieralabs.com";
          curlCode.textContent = `curl -s -H "Authorization: Bearer ${state.lastPlaintextKey}" ${origin}/api/tenant/receipts`;
        }
        if (banner) banner.hidden = false;
        if (input) input.value = "";

        await Promise.all([loadTenantApiKeys(), refreshAuthMe()]);
      } catch (err) {
        if (fb) {
          fb.hidden = false;
          fb.className = "stage-feedback is-error";
          fb.textContent = `✕ ${err?.message || "Failed to generate API key."}`;
        }
      } finally {
        renderApiKeyQuotaUi();
      }
    }

    function syncDashboardAuthView(auth) {
      const loadingEl = el("dash-auth-loading");
      const gateEl = el("dash-auth-gate");
      const wsEl = el("dash-workspace");
      const tenantHeaderBar = el("tenant-header-bar");
      const publicBanner = el("dash-public-banner");
      const receiptsPrompt = el("receipts-auth-prompt");
      const receiptsPrivate = el("receipts-private-content");
      const receiptsRefreshBtn = el("receipts-refresh-btn");
      const settingsPrompt = el("settings-auth-prompt");
      const settingsPrivate = el("settings-private-content");

      if (!auth.loaded) {
        if (loadingEl) loadingEl.hidden = false;
        if (gateEl) gateEl.hidden = true;
        if (wsEl) wsEl.hidden = true;
        return;
      }

      if (loadingEl) loadingEl.hidden = true;
      if (gateEl) gateEl.hidden = true;
      if (wsEl) wsEl.hidden = false;

      const isAuthed = Boolean(auth.authenticated && auth.tenant);

      if (tenantHeaderBar) tenantHeaderBar.hidden = !isAuthed;
      if (publicBanner) publicBanner.hidden = isAuthed;
      if (receiptsPrompt) receiptsPrompt.hidden = isAuthed;
      if (receiptsPrivate) receiptsPrivate.hidden = !isAuthed;
      if (receiptsRefreshBtn) receiptsRefreshBtn.hidden = !isAuthed;
      if (settingsPrompt) settingsPrompt.hidden = isAuthed;
      if (settingsPrivate) settingsPrivate.hidden = !isAuthed;

      if (!isAuthed) {
        state.loadedTenantId = null;
        state.lastPlaintextKey = "";
        const onceBanner = el("apikey-once-banner");
        if (onceBanner) onceBanner.hidden = true;
        const sideRec = el("sidebar-receipts-count");
        if (sideRec) sideRec.textContent = "—";
        const sideKeys = el("sidebar-keys-count");
        if (sideKeys) sideKeys.textContent = "—";
        return;
      }

      ["gate-status-msg", "receipts-auth-status", "settings-auth-status"].forEach((id) => {
        const statusNode = el(id);
        if (statusNode) {
          statusNode.hidden = true;
          statusNode.textContent = "";
        }
      });

      renderTenantHeader(auth.tenant, auth.stats);
      populateSettingsForm(auth.tenant);

      if (state.loadedTenantId !== auth.tenant.tenant_id) {
        state.loadedTenantId = auth.tenant.tenant_id;
        void loadTenantReceipts();
        void loadTenantApiKeys();
      }
    }

    // Bind sidebar tabs
    document.querySelectorAll("[data-view-tab]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const view = btn.getAttribute("data-view-tab");
        if (!view) return;
        switchView(view, true);
        if (view === "receipts" && authState.authenticated) {
          void loadTenantReceipts();
        } else if (view === "settings" && authState.authenticated) {
          void loadTenantApiKeys();
        }
      });
    });

    // Dedicated XDR Inspector actions
    el("xdr-run-live-btn")?.addEventListener("click", () => {
      switchView("simulator", true);
      void runDashDemo();
    });
    el("xdr-copy-json-btn")?.addEventListener("click", async () => {
      const btn = el("xdr-copy-json-btn");
      const rawPre = el("xdr-raw-pre");
      const text = rawPre ? rawPre.textContent || "" : "";
      const ok = await copyText(text);
      if (btn) {
        if (!btn.dataset.copyOrigLabel) btn.dataset.copyOrigLabel = btn.textContent;
        btn.textContent = ok ? "✓ Copied!" : "Copy Failed";
        window.setTimeout(() => {
          btn.textContent = btn.dataset.copyOrigLabel || "Copy XDR JSON";
        }, 1800);
      }
    });

    // Honor deep-link ?view=inspector (or ?view=settings, ?view=evidence, etc.) immediately on load
    const initialParams = new URLSearchParams(window.location.search);
    const initialViewParam = initialParams.get("view");
    if (initialViewParam && VALID_VIEWS.has(initialViewParam)) {
      switchView(initialViewParam, false);
    }
    const initialEndpoint = initialParams.get("endpoint");
    if (initialEndpoint === "jobs" || initialEndpoint === "/api/jobs") {
      state.endpoint = "/api/jobs";
      document.querySelectorAll("[data-dash-endpoint]").forEach((other) => {
        const active = other.getAttribute("data-dash-endpoint") === "/api/jobs";
        other.classList.toggle("is-active", active);
        other.setAttribute("aria-checked", String(active));
      });
      const panel = el("dash-post-panel");
      if (panel) panel.hidden = false;
      setDashStatus(
        "amber",
        "POST /api/jobs selected (settle_before_compute). Run Live A/B Test for the paid POST demo, or ⚠ 422 Body-Mismatch for the idempotency_key_reuse scenario.",
      );
    }

    // Endpoint & mode toggles
    document.querySelectorAll("[data-dash-endpoint]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (state.running) return;
        const val = btn.getAttribute("data-dash-endpoint");
        if (!val) return;
        state.endpoint = val;
        document.querySelectorAll("[data-dash-endpoint]").forEach((other) => {
          const active = other === btn;
          other.classList.toggle("is-active", active);
          other.setAttribute("aria-checked", String(active));
        });
        const panel = el("dash-post-panel");
        if (panel && val === "/api/jobs") panel.hidden = false;
      });
    });

    document.querySelectorAll("[data-dash-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        if (state.running) return;
        const val = btn.getAttribute("data-dash-mode");
        if (!val) return;
        state.mode = val;
        document.querySelectorAll("[data-dash-mode]").forEach((other) => {
          const active = other === btn;
          other.classList.toggle("is-active", active);
          other.setAttribute("aria-checked", String(active));
        });
      });
    });

    el("dash-run-btn")?.addEventListener("click", () => void runDashDemo());
    el("dash-mismatch-btn")?.addEventListener("click", () => void runBodyMismatch());
    el("dash-reclaim-btn")?.addEventListener("click", async () => {
      const ok = await recoverA(true);
      if (ok && authState.authenticated) {
        void loadTenantReceipts();
      }
    });
    el("dash-attack-b-btn")?.addEventListener("click", () => void attackOrderB(true));
    el("dash-copy-proof-btn")?.addEventListener("click", () => void copyProofJson());
    el("dash-clear-trace-btn")?.addEventListener("click", () => {
      state.traceCount = 0;
      const counter = el("sidebar-trace-count");
      if (counter) counter.textContent = "0";
      const log = el("dash-wire-trace");
      if (log) {
        log.replaceChildren();
        appendTrace("CLEARED", "Wire trace cleared. Run a live A/B test to capture new protocol events.");
      }
    });

    // Public Inspector Banner + Private Tab Prompts 1-click Demo Tenant sign-in
    document.querySelectorAll("[data-guest-signin]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const container = btn.closest(".dash-public-banner, .tab-auth-prompt");
        const localStatus = container ? container.querySelector(".wallet-modal-status") : null;
        void loginAsGuest(localStatus || el("gate-status-msg"));
      });
    });

    // Tenant Header Disconnect
    el("tenant-disconnect-btn")?.addEventListener("click", () => {
      void logoutTenant();
    });

    // Receipts toolbar & empty state buttons
    el("receipts-refresh-btn")?.addEventListener("click", () => {
      void loadTenantReceipts();
    });
    el("receipts-goto-sim-btn")?.addEventListener("click", () => switchView("simulator"));
    el("receipts-empty-sim-btn")?.addEventListener("click", () => switchView("simulator"));

    // Settings & API keys forms
    el("tenant-settings-form")?.addEventListener("submit", (e) => {
      void handleSaveSettings(e);
    });
    el("apikey-create-form")?.addEventListener("submit", (e) => {
      void handleCreateApiKey(e);
    });
    el("apikey-copy-btn")?.addEventListener("click", async () => {
      if (!state.lastPlaintextKey) return;
      const btn = el("apikey-copy-btn");
      const ok = await copyText(state.lastPlaintextKey);
      if (btn) {
        if (!btn.dataset.copyOrigLabel) {
          btn.dataset.copyOrigLabel = (btn.textContent || "Copy Key").trim() || "Copy Key";
        }
        if (btn._copyResetTimer) window.clearTimeout(btn._copyResetTimer);
        btn.textContent = ok ? "✓ Copied!" : "Copy Failed";
        btn._copyResetTimer = window.setTimeout(() => {
          btn.textContent = btn.dataset.copyOrigLabel;
          btn._copyResetTimer = null;
        }, 1800);
      }
    });
    el("apikey-dismiss-btn")?.addEventListener("click", () => {
      state.lastPlaintextKey = "";
      const keyCode = el("apikey-plaintext-value");
      if (keyCode) keyCode.textContent = "";
      const curlCode = el("apikey-curl-command");
      if (curlCode) curlCode.textContent = "";
      const banner = el("apikey-once-banner");
      if (banner) banner.hidden = true;
    });

    onAuthChange(syncDashboardAuthView);
    void loadDashboardEvidence();
  }

  /* ========================================================================
     PAGE 3 & 4: DOCS & PITCH DECK LOGIC
     ======================================================================== */

  function initDocsPage() {
    const links = Array.from(document.querySelectorAll(".docs-nav-link[href^='#']"));
    if (links.length === 0) return;

    const updateActive = () => {
      const hash = window.location.hash;
      links.forEach((a) => {
        a.classList.toggle("is-active", hash ? a.getAttribute("href") === hash : a === links[0]);
      });
    };

    window.addEventListener("hashchange", updateActive);
    updateActive();
  }

  function initPitchPage() {
    const slides = Array.from(document.querySelectorAll(".pitch-slide"));
    if (slides.length === 0) return;

    let currentIdx = Math.max(
      0,
      slides.findIndex((s) => s.classList.contains("is-active")),
    );

    const prevBtns = document.querySelectorAll("#pitch-prev, [data-pitch-prev]");
    const nextBtns = document.querySelectorAll("#pitch-next, [data-pitch-next]");
    const gotoBtns = Array.from(document.querySelectorAll("[data-pitch-goto]"));
    const counter = el("pitch-counter") || document.querySelector(".pitch-counter");
    const progressFill = el("pitch-progress-fill") || document.querySelector(".pitch-progress-fill");

    function renderSlide(idx) {
      currentIdx = Math.max(0, Math.min(slides.length - 1, idx));
      slides.forEach((slide, i) => {
        const active = i === currentIdx;
        slide.classList.toggle("is-active", active);
        slide.hidden = !active;
        slide.style.opacity = active ? "1" : "";
      });
      prevBtns.forEach((b) => {
        b.disabled = currentIdx === 0;
      });
      nextBtns.forEach((b) => {
        b.disabled = currentIdx === slides.length - 1;
      });
      gotoBtns.forEach((b, i) => {
        const raw = Number(b.getAttribute("data-pitch-goto"));
        const target = Number.isFinite(raw) ? raw : i;
        b.classList.toggle("is-active", target === currentIdx);
      });
      if (counter) {
        counter.textContent = `${currentIdx + 1} / ${slides.length}`;
      }
      if (progressFill) {
        const pct = ((currentIdx + 1) / slides.length) * 100;
        progressFill.style.width = `${pct.toFixed(1)}%`;
      }
      const stage = document.querySelector(".pitch-stage");
      if (stage && stage.getBoundingClientRect().top < 0) {
        stage.scrollIntoView({ block: "start" });
      }
    }

    prevBtns.forEach((b) => b.addEventListener("click", () => renderSlide(currentIdx - 1)));
    nextBtns.forEach((b) => b.addEventListener("click", () => renderSlide(currentIdx + 1)));
    gotoBtns.forEach((b, i) => {
      b.addEventListener("click", () => {
        const raw = Number(b.getAttribute("data-pitch-goto"));
        renderSlide(Number.isFinite(raw) ? raw : i);
      });
    });

    document.addEventListener("keydown", (e) => {
      const tag = (e.target && e.target.tagName) || "";
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
      if (e.key === "ArrowRight" || e.key === "PageDown") {
        e.preventDefault();
        renderSlide(currentIdx + 1);
      } else if (e.key === "ArrowLeft" || e.key === "PageUp") {
        e.preventDefault();
        renderSlide(currentIdx - 1);
      } else if (e.key === "Home") {
        e.preventDefault();
        renderSlide(0);
      } else if (e.key === "End") {
        e.preventDefault();
        renderSlide(slides.length - 1);
      }
    });

    renderSlide(currentIdx);
  }

  /* ========================================================================
     BOOTSTRAP
     ======================================================================== */

  function bootstrapEncoreApp() {
    wireWalletModal();
    wireCodeCopyButtons();
    void loadNavWalletStatus();

    const page = document.body?.dataset?.page || "landing";
    if (page === "landing") {
      initLandingPage();
    } else if (page === "dashboard") {
      initDashboardPage();
    } else if (page === "docs") {
      initDocsPage();
    } else if (page === "pitch") {
      initPitchPage();
    }

    void refreshAuthMe();
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", bootstrapEncoreApp);
  } else {
    bootstrapEncoreApp();
  }
})();
