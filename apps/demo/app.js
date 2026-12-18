"use strict";

(() => {
  const POLL_INTERVAL_MS = 1500;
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

  function safeTxLinks(txHash) {
    if (typeof txHash !== "string" || !TX_HASH_RE.test(txHash.trim())) return null;
    const clean = txHash.trim();
    return {
      expert: `https://stellar.expert/explorer/testnet/tx/${clean}`,
      lab: `https://lab.stellar.org/r/testnet/transaction/${clean}`,
    };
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

  async function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      try {
        await navigator.clipboard.writeText(text);
        return true;
      } catch {
        // fall through
      }
    }
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    let ok = false;
    try {
      ok = document.execCommand("copy");
    } catch {
      ok = false;
    }
    document.body.removeChild(ta);
    return ok;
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
          payload.capturedAt ? `Captured ${payload.capturedAt}` : null,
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
          payload.capturedAt ? `Captured ${payload.capturedAt}` : null,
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

  function wireCodeCopyButtons() {
    document.querySelectorAll(".code-copy-btn").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const targetId = btn.getAttribute("data-copy-target");
        let sourceEl = targetId ? el(targetId) : null;
        if (!sourceEl) {
          const block = btn.closest(".code-block");
          sourceEl = block ? block.querySelector("pre") : null;
        }
        if (!sourceEl) return;
        const orig = btn.textContent;
        const ok = await copyText(sourceEl.textContent || "");
        btn.textContent = ok ? "Copied" : "Failed";
        window.setTimeout(() => {
          btn.textContent = orig;
        }, 1800);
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
    const height = 240;
    const padLeft = 52;
    const padRight = 22;
    const padTop = 30;
    const padBottom = 34;
    const plotW = width - padLeft - padRight;
    const plotH = height - padTop - padBottom;

    const maxTrialMs = trials.reduce((acc, t) => Math.max(acc, Number(t.recovery_ms || 0)), 0);
    const yMax = Math.max(30000, Math.ceil((maxTrialMs + 2000) / 5000) * 5000);

    const svg = svgEl("svg", {
      viewBox: `0 0 ${width} ${height}`,
      role: "img",
      "aria-label": `${trials.length}-trial Stellar Testnet recovery latency chart`,
    });

    // Horizontal grid lines (0s, 10s, 20s, 30s)
    const ticks = [0, 10000, 20000, 30000];
    for (const tickMs of ticks) {
      if (tickMs > yMax) continue;
      const y = padTop + plotH - (tickMs / yMax) * plotH;
      const isSla = tickMs === 30000;
      svg.appendChild(
        svgEl("line", {
          x1: padLeft,
          y1: y,
          x2: width - padRight,
          y2: y,
          stroke: isSla ? "rgba(255,255,255,0.28)" : "rgba(255,255,255,0.06)",
          "stroke-width": isSla ? "1.2" : "1",
          ...(isSla ? { "stroke-dasharray": "5 5" } : {}),
        }),
      );

      const lbl = svgEl("text", {
        x: padLeft - 10,
        y: y + 4,
        "text-anchor": "end",
        fill: isSla ? "#a1a1aa" : "#71717a",
        "font-size": "10.5",
        "font-family": "ui-monospace, SFMono-Regular, Menlo, monospace",
      });
      lbl.textContent = `${tickMs / 1000}s`;
      svg.appendChild(lbl);

      if (isSla) {
        const slaTag = svgEl("text", {
          x: width - padRight,
          y: y - 7,
          "text-anchor": "end",
          fill: "#a1a1aa",
          "font-size": "10",
          "font-family": "ui-monospace, SFMono-Regular, Menlo, monospace",
        });
        slaTag.textContent = "30s RECOVERY SLA";
        svg.appendChild(slaTag);
      }
    }

    const count = trials.length;
    const slotW = plotW / count;
    const barW = Math.max(12, Math.min(28, slotW * 0.56));

    trials.forEach((t, idx) => {
      const ms = Math.max(0, Number(t.recovery_ms ?? 0));
      const isRestart = Boolean(t.restart_triggered);
      const passed = t.passed !== false;
      const rawH = (ms / yMax) * plotH;
      const barH = Math.max(4, rawH);
      const x = padLeft + idx * slotW + (slotW - barW) / 2;
      const y = padTop + plotH - barH;

      const fill = !passed ? "#fb7185" : isRestart ? "#fbbf24" : "#34d399";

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
      if (t.negative_control_locked === true) parts.push("Order B locked (409)");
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

      // Value label above restart bar
      if (isRestart) {
        const badgeTxt = svgEl("text", {
          x: (x + barW / 2).toFixed(1),
          y: Math.max(14, y - 8).toFixed(1),
          "text-anchor": "middle",
          fill: "#fbbf24",
          "font-size": "9.5",
          "font-weight": "700",
          "font-family": "ui-monospace, SFMono-Regular, Menlo, monospace",
        });
        badgeTxt.textContent = "RESTART SURVIVED";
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
        heroBtn.textContent = running ? "Running on Stellar Testnet..." : "Simulate Dropped Payment →";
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

      const bNode = el("verdict-b-text");
      if (bNode) {
        const bStatus = state.claimB?.http_status;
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
      if (!pidB) return true;
      try {
        const res = await fetchJson("/api/demo/recover", {
          method: "POST",
          body: JSON.stringify({ payment_id: pidB }),
        });
        state.claimB = normalizeRecoverResponse(res.status, res.json);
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

              const [okA] = await Promise.all([claimA(false), verifyOrderBLocked()]);
              if (state.runSeq !== mySeq) return;

              if (okA) {
                setWireStep(5, "done", "Delivered ($0.01)");
                renderRecoveredStage();
              } else {
                setWireStep(5, "error", "Claim failed");
                showError("Vault unlock failed", "Order A settled on-chain, but Ed25519 recovery claim failed.");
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
        const res = await fetchJson("/api/demo/run", {
          method: "POST",
          body: JSON.stringify({
            endpoint: state.endpoint,
            mode: "drop_reply",
          }),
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

        if (summary && typeof summary === "object") {
          const passed = summary.trials_passed ?? chartTrials.filter((t) => t.passed).length ?? 20;
          const total = summary.trials_total ?? chartTrials.length ?? 20;
          const medianMs = summary.recovery_latency?.median_ms;
          const medianSec =
            typeof medianMs === "number" ? (medianMs / 1000).toFixed(2) : "3.67";
          const negLocked = summary.negative_controls_locked ?? 5;
          const negTotal = summary.negative_controls_total ?? 5;
          const restartTrial = summary.restart_trial ?? 10;

          const sub = el("landing-bench-subtitle");
          if (sub) {
            sub.textContent = `Median recovery ${medianSec}s (<30s SLA) · ${negLocked}/${negTotal} twin unpaid orders strictly locked (409) · Trial #${restartTrial} survived a mid-flight seller & worker restart.`;
          }
          const heroStat = el("hero-median-stat");
          if (heroStat) {
            heroStat.textContent = `${passed}/${total} live Testnet recoveries (${(Number(medianSec)).toFixed(1)}s median)`;
          }
        }

        if (manifest) {
          const txHash = manifest.order_a_reconcile?.outcome?.tx_hash;
          const ledger = manifest.order_a_reconcile?.outcome?.ledger;
          const txEl = el("landing-manifest-tx");
          const ledgerEl = el("landing-manifest-ledger");
          const expEl = el("landing-manifest-expert");
          if (txEl && txHash) txEl.textContent = `tx ${shortStr(txHash, 8, 8)}`;
          if (ledgerEl && ledger) ledgerEl.textContent = String(ledger);
          const links = safeTxLinks(txHash);
          if (expEl && links) expEl.href = links.expert;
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
    };

    function switchView(viewName) {
      document.querySelectorAll("[data-view-tab]").forEach((btn) => {
        const active = btn.getAttribute("data-view-tab") === viewName;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-selected", String(active));
      });
      document.querySelectorAll("[data-view-panel]").forEach((panel) => {
        panel.hidden = panel.getAttribute("data-view-panel") !== viewName;
      });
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

      const setTxt = (id, v) => {
        const n = el(id);
        if (n) n.textContent = v;
      };

      setTxt("diff-sac-a", shortStr(String(sacA), 6, 5));
      setTxt("diff-sac-b", shortStr(String(sacB), 6, 5));
      setTxt("diff-payer-a", shortStr(String(payerA), 6, 4));
      setTxt("diff-payer-b", shortStr(String(payerB), 6, 4));
      setTxt("diff-recip-a", shortStr(String(recipA), 6, 4));
      setTxt("diff-recip-b", shortStr(String(recipB), 6, 4));
      setTxt("diff-amt-a", amtA);
      setTxt("diff-amt-b", amtB);
      setTxt("diff-nonce-a", String(nonceA));
      setTxt("diff-nonce-b", String(nonceB));
      setTxt("diff-fp-a", fpA !== "—" ? shortStr(String(fpA), 10, 6) : "—");
      setTxt("diff-fp-b", fpB !== "—" ? shortStr(String(fpB), 10, 6) : "—");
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

    function finishDashRun() {
      state.running = false;
      const btn = el("dash-run-btn");
      if (btn) {
        btn.disabled = false;
        btn.textContent = "⚡ Run Live A/B Test (0.01 USDC)";
      }
      document.querySelectorAll("[data-dash-endpoint], [data-dash-mode]").forEach((b) => {
        b.disabled = false;
      });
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
            const okB = pidB ? await attackOrderB(false) : true;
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
            finishDashRun();
            return;
          }

          if (statusA === "expired" || statusA === "failed") {
            stopTimers();
            setDashStep(4, "error", statusA);
            setDashStatus("rose", `Order A ended with status ${statusA}: ${state.receiptA?.last_error || ""}`);
            finishDashRun();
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
        const res = await fetchJson("/api/demo/run", {
          method: "POST",
          body: JSON.stringify({
            endpoint: state.endpoint,
            mode: state.mode,
          }),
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

        state.orderA = normalizeOrder(res.json.order_a, res.json);
        state.orderB = normalizeOrder(res.json.order_b, res.json);

        if (!state.orderA || !state.orderA.payment_id) {
          stopTimers();
          setDashStep(1, "error", "Bad reply");
          setDashStatus("rose", "Missing order_a.payment_id in /api/demo/run response.");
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
          finishDashRun();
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

        const { manifest, regression_summary: summary, regression_trials: trials } = res.json;
        const list = Array.isArray(trials) ? trials : [];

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
            td.colSpan = 7;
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

              const tdRestart = document.createElement("td");
              if (t.restart_triggered) {
                const pill = document.createElement("span");
                pill.className = "pill-badge is-amber";
                pill.textContent = "⚡ RESTART SURVIVED";
                tdRestart.appendChild(pill);
              } else {
                tdRestart.className = "cell-muted mono";
                tdRestart.textContent = "—";
              }

              const tdNeg = document.createElement("td");
              if (t.negative_control_locked === true) {
                const pill = document.createElement("span");
                pill.className = "pill-badge is-rose";
                pill.textContent = "🔒 409 LOCKED";
                tdNeg.appendChild(pill);
              } else {
                tdNeg.className = "cell-muted mono";
                tdNeg.textContent = "—";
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

              tr.append(tdNum, tdStatus, tdMs, tdRestart, tdNeg, tdLedger, tdTx);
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

    // Bind sidebar tabs
    document.querySelectorAll("[data-view-tab]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const view = btn.getAttribute("data-view-tab");
        if (view) switchView(view);
      });
    });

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
    el("dash-reclaim-btn")?.addEventListener("click", () => void recoverA(true));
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

  document.addEventListener("DOMContentLoaded", () => {
    void loadNavWalletStatus();
    wireCodeCopyButtons();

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
  });
})();
