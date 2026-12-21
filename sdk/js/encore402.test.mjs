import test from "node:test";
import assert from "node:assert/strict";

import {
  ENCORE402_SDK_VERSION,
  EncoreRecoveryError,
  EncoreTenantClient,
  computeSha256Hex,
  encoreFetch,
  encorePaidPost,
} from "./encore402.mjs";

function jsonResponse(status, body, extraHeaders = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      "Content-Type": "application/json",
      ...extraHeaders,
    },
  });
}

test("ENCORE402_SDK_VERSION and computeSha256Hex support strings and Uint8Array", async () => {
  assert.equal(ENCORE402_SDK_VERSION, "0.1.0");

  const expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
  assert.equal(await computeSha256Hex("abc"), expected);
  assert.equal(await computeSha256Hex(new TextEncoder().encode("abc")), expected);
});

test("Test 1: 402 -> pay() called once -> 202 dropped reply -> poll pending then paid -> challenge -> signChallenge -> claim 200 -> SHA-256 verified", async () => {
  const originalPayload = {
    endpoint: "/api/fee-stats",
    network: "stellar:testnet",
    feeStats: { minFee: 100, medianFee: 200 },
  };
  const payloadSha256 = await computeSha256Hex(JSON.stringify(originalPayload));
  const settledTxHash = "4c585674613b4768a485b47eced087f6e0640380c2bd8f9b5bb0293a9a00366f";
  const paymentId = "order-a-recovery-test-1";

  let payCalls = 0;
  let signCalls = 0;
  let receiptPolls = 0;
  const events = [];

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};

    if (method === "GET" && u.pathname === "/api/fee-stats") {
      assert.equal(headers["X-Payment-Id"], paymentId);

      // Initial unpaid request -> 402 Payment Required
      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, {
          x402Version: 2,
          resource: {
            url: "https://encore402.sieralabs.com/api/fee-stats",
            description: "Live Stellar Testnet Soroban fee stats snapshot (0.01 USDC)",
            mimeType: "application/json",
          },
          accepts: [
            {
              scheme: "exact",
              network: "stellar:testnet",
              amount: "100000",
              asset: "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA",
              payTo: "GBOB7J5RTESTNETSELLERADDR",
              maxTimeoutSeconds: 60,
              extra: { areFeesSponsored: true },
            },
          ],
        });
      }

      // Paid request suffers dropped /settle reply -> 202 Accepted (do NOT repay!)
      assert.equal(headers["PAYMENT-SIGNATURE"], "bW9jay14NDAyLXNpZ25hdHVyZQ==");
      return jsonResponse(202, {
        status: "unknown_do_not_repay",
        message: "Settlement status unknown — do not pay again",
        payment_id: paymentId,
        payload_sha256: payloadSha256,
        start_ledger: 6303641,
        compute_count: 1,
      });
    }

    if (method === "GET" && u.pathname === `/api/receipts/${paymentId}`) {
      receiptPolls += 1;
      if (receiptPolls === 1) {
        return jsonResponse(200, {
          payment_id: paymentId,
          status: "unknown_do_not_repay",
          payload_sha256: payloadSha256,
          settled_tx_hash: null,
          settled_ledger: null,
          compute_count: 1,
          recovery_count: 0,
        });
      }
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: payloadSha256,
        settled_tx_hash: settledTxHash,
        settled_ledger: 6303643,
        compute_count: 1,
        recovery_count: 0,
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/challenge") {
      const body = JSON.parse(String(init.body));
      assert.equal(body.payment_id, paymentId);
      return jsonResponse(200, {
        challenge_nonce: "nonce-single-use-1",
        payment_id: paymentId,
        payer_address: "GCRWBOHYTESTNETPAYERADDR",
        domain: "encore402.sieralabs.com",
        expires_at_unix: 1999999999,
        canonical_message: `encore402-recovery|encore402.sieralabs.com|${paymentId}|nonce-single-use-1`,
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/claim") {
      const body = JSON.parse(String(init.body));
      assert.deepEqual(body, {
        payment_id: paymentId,
        challenge_nonce: "nonce-single-use-1",
        signature_b64: "ZWQyNTUxOS1vd25lcnNoaXAtc2ln",
      });
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: payloadSha256,
        digest_verified: true,
        settled_tx_hash: settledTxHash,
        settled_ledger: 6303643,
        compute_count: 1,
        recovery_count: 1,
        payload: originalPayload,
      });
    }

    throw new Error(`Unexpected fetch: ${method} ${url}`);
  };

  const result = await encoreFetch("https://encore402.sieralabs.com/api/fee-stats", {
    paymentId,
    fetchImpl: mockFetch,
    pollIntervalMs: 5,
    pollTimeoutMs: 2000,
    onEvent: (ev) => events.push(ev.type),
    pay: async (requirements, ctx) => {
      payCalls += 1;
      assert.equal(ctx.paymentId, paymentId);
      assert.equal(requirements.x402Version, 2);
      return "bW9jay14NDAyLXNpZ25hdHVyZQ==";
    },
    signChallenge: async (canonicalMessage, challenge) => {
      signCalls += 1;
      assert.ok(canonicalMessage.includes(paymentId));
      assert.equal(challenge.challenge_nonce, "nonce-single-use-1");
      return "ZWQyNTUxOS1vd25lcnNoaXAtc2ln";
    },
  });

  assert.equal(payCalls, 1, "pay() MUST be invoked exactly once");
  assert.equal(signCalls, 1);
  assert.equal(receiptPolls, 2);
  assert.equal(result.status, 200);
  assert.equal(result.paymentId, paymentId);
  assert.equal(result.recovered, true);
  assert.equal(result.digestVerified, true);
  assert.deepEqual(result.data, originalPayload);
  assert.equal(result.settledTxHash, settledTxHash);
  assert.equal(result.settledLedger, 6303643);
  assert.equal(result.computeCount, 1);
  assert.equal(result.recoveryCount, 1);
  assert.ok(events.includes("recovery_claimed"));
});

test("Test 2: Negative Control 409 Conflict throws EncoreRecoveryError without calling pay() a second time", async () => {
  const paymentId = "order-b-negative-control-409";
  let payCalls = 0;

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};

    if (method === "GET" && u.pathname === "/api/fee-stats") {
      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, {
          x402Version: 2,
          resource: { url: String(url), description: "fee-stats", mimeType: "application/json" },
          accepts: [{ scheme: "exact", network: "stellar:testnet", amount: "100000" }],
        });
      }
      // Simulate gateway timeout after payment submission
      return jsonResponse(504, { error: "gateway_timeout" });
    }

    if (method === "GET" && u.pathname === `/api/receipts/${paymentId}`) {
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: "a".repeat(64),
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/challenge") {
      return jsonResponse(200, {
        challenge_nonce: "nonce-neg-b",
        payment_id: paymentId,
        payer_address: "GCRWBOHYTESTNETPAYERADDR",
        domain: "encore402.sieralabs.com",
        expires_at_unix: 1999999999,
        canonical_message: "encore402-recovery|negative-control",
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/claim") {
      return jsonResponse(409, {
        status: "unknown_do_not_repay",
        error: "receipt_not_paid",
        message: "Receipt is not in paid status; encrypted payload remains locked",
      });
    }

    throw new Error(`Unexpected fetch: ${method} ${url}`);
  };

  await assert.rejects(
    () =>
      encoreFetch("https://encore402.sieralabs.com/api/fee-stats", {
        paymentId,
        fetchImpl: mockFetch,
        pollIntervalMs: 5,
        pollTimeoutMs: 1000,
        pay: async () => {
          payCalls += 1;
          return "bW9jay1wYXktb25jZQ==";
        },
        signChallenge: async () => "c2lnLW5lZ2F0aXZlLWI=",
      }),
    (err) => {
      assert.ok(err instanceof EncoreRecoveryError);
      assert.equal(err.status, 409);
      assert.equal(err.code, "receipt_not_paid");
      assert.match(err.message, /remains locked/i);
      return true;
    }
  );

  assert.equal(payCalls, 1, "pay() MUST NOT be called a second time on 409 Conflict");
});

test("Test 3: 410 Gone after payload retention expiry returns settlement proof cleanly", async () => {
  const paymentId = "order-a-purged-410";
  const settledTxHash = "7184c9ec38beec8673e18dc10eb4c4472df69c8f29b333de8349f2fcf91d5208";
  let payCalls = 0;

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};

    if (method === "GET" && u.pathname === "/api/ledger-head") {
      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, {
          x402Version: 2,
          resource: { url: String(url), description: "ledger-head", mimeType: "application/json" },
          accepts: [{ scheme: "exact", network: "stellar:testnet", amount: "100000" }],
        });
      }
      return jsonResponse(202, {
        status: "unknown_do_not_repay",
        payment_id: paymentId,
      });
    }

    if (method === "GET" && u.pathname === `/api/receipts/${paymentId}`) {
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: "b".repeat(64),
        settled_tx_hash: settledTxHash,
        settled_ledger: 6304950,
        payload_available: false,
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/challenge") {
      return jsonResponse(200, {
        challenge_nonce: "nonce-purged-410",
        payment_id: paymentId,
        payer_address: "GCRWBOHYTESTNETPAYERADDR",
        domain: "encore402.sieralabs.com",
        expires_at_unix: 1999999999,
        canonical_message: "encore402-recovery|purged-410",
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/claim") {
      return jsonResponse(410, {
        error: "payload_purged_after_retention",
        message:
          "Encrypted payload was purged after the retention window; settlement proof remains valid without re-charging.",
        payment_id: paymentId,
        status: "paid",
        payload_sha256: "b".repeat(64),
        settled_tx_hash: settledTxHash,
        settled_ledger: 6304950,
        payload_expires_at: "2026-12-18T08:00:00Z",
      });
    }

    throw new Error(`Unexpected fetch: ${method} ${url}`);
  };

  const result = await encoreFetch("https://encore402.sieralabs.com/api/ledger-head", {
    paymentId,
    fetchImpl: mockFetch,
    pollIntervalMs: 5,
    pollTimeoutMs: 1000,
    pay: async () => {
      payCalls += 1;
      return "bW9jay1wYXktNDEw";
    },
    signChallenge: async () => "c2lnLTQxMA==",
  });

  assert.equal(payCalls, 1);
  assert.equal(result.status, 410);
  assert.equal(result.purged, true);
  assert.equal(result.recovered, false);
  assert.equal(result.settledTxHash, settledTxHash);
  assert.equal(result.settledLedger, 6304950);
  assert.equal(result.data, null);
});

test("Test 4: EncoreTenantClient sends Authorization Bearer on listReceipts() and JSON-RPC 2.0 on mcpCall()", async () => {
  const captured = [];
  const placeholderKey = "enc_live_your_key_here";

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};
    const parsedBody = init.body ? JSON.parse(String(init.body)) : null;

    captured.push({ method, path: u.pathname, headers, body: parsedBody });

    if (method === "GET" && u.pathname === "/api/tenant/receipts") {
      return jsonResponse(200, {
        tenant_id: "tenant_01",
        receipts: [{ payment_id: "order-1", status: "paid" }],
      });
    }

    if (method === "GET" && u.pathname === "/api/auth/me") {
      return jsonResponse(200, {
        authenticated: true,
        auth_method: "api_key",
        tenant: { tenant_id: "tenant_01", display_name: "Demo Tenant" },
      });
    }

    if (method === "PATCH" && u.pathname === "/api/tenant/settings") {
      return jsonResponse(200, {
        tenant: { tenant_id: "tenant_01", display_name: parsedBody.display_name },
      });
    }

    if (method === "GET" && u.pathname === "/api/receipts/order-1") {
      return jsonResponse(200, { payment_id: "order-1", status: "paid" });
    }

    if (method === "GET" && u.pathname === "/.well-known/agent.json") {
      return jsonResponse(200, {
        name: "Encore402 Recovery Middleware",
        url: "https://encore402.sieralabs.com",
      });
    }

    if (method === "POST" && u.pathname === "/mcp") {
      if (parsedBody.method === "tools/list") {
        return jsonResponse(200, {
          jsonrpc: "2.0",
          id: parsedBody.id,
          result: {
            tools: [{ name: "encore_get_receipt", description: "Fetch receipt state" }],
          },
        });
      }
      if (parsedBody.method === "tools/call") {
        return jsonResponse(200, {
          jsonrpc: "2.0",
          id: parsedBody.id,
          result: {
            content: [{ type: "text", text: JSON.stringify({ payment_id: "order-1", status: "paid" }) }],
          },
        });
      }
    }

    throw new Error(`Unexpected fetch: ${method} ${url}`);
  };

  const client = new EncoreTenantClient({
    baseUrl: "https://encore402.sieralabs.com/",
    apiKey: placeholderKey,
    fetchImpl: mockFetch,
  });

  const receipts = await client.listReceipts();
  assert.equal(receipts.tenant_id, "tenant_01");
  assert.equal(receipts.receipts.length, 1);

  const me = await client.me();
  assert.equal(me.authenticated, true);

  const settings = await client.updateSettings({ display_name: "Updated Seller" });
  assert.equal(settings.tenant.display_name, "Updated Seller");

  const receipt = await client.getReceipt("order-1");
  assert.equal(receipt.status, "paid");

  const agentCard = await client.getAgentCard();
  assert.equal(agentCard.name, "Encore402 Recovery Middleware");

  const tools = await client.mcpListTools();
  assert.equal(tools.tools[0].name, "encore_get_receipt");

  const callResult = await client.mcpCall("encore_get_receipt", { payment_id: "order-1" });
  assert.ok(Array.isArray(callResult.content));

  // Verify Authorization Bearer on listReceipts()
  const listCall = captured.find((c) => c.path === "/api/tenant/receipts");
  assert.ok(listCall);
  assert.equal(listCall.headers.Authorization, `Bearer ${placeholderKey}`);

  // Verify JSON-RPC 2.0 + Authorization Bearer on mcpCall()
  const mcpToolCall = captured.find(
    (c) => c.path === "/mcp" && c.body?.method === "tools/call"
  );
  assert.ok(mcpToolCall);
  assert.equal(mcpToolCall.headers.Authorization, `Bearer ${placeholderKey}`);
  assert.equal(mcpToolCall.body.jsonrpc, "2.0");
  assert.equal(typeof mcpToolCall.body.id, "number");
  assert.deepEqual(mcpToolCall.body.params, {
    name: "encore_get_receipt",
    arguments: { payment_id: "order-1" },
  });
});

test("Direct 200 OK after 402 verifies X-Encore-Digest and rejects tampered digest", async () => {
  const payload = { endpoint: "/api/fee-stats", ok: true };
  const raw = JSON.stringify(payload);
  const digest = await computeSha256Hex(raw);
  let payCalls = 0;

  const okFetch = async (_url, init = {}) => {
    if (!init.headers["PAYMENT-SIGNATURE"]) {
      return jsonResponse(402, {
        x402Version: 2,
        resource: { url: "https://encore402.sieralabs.com/api/fee-stats", description: "fee", mimeType: "application/json" },
        accepts: [{ scheme: "exact", network: "stellar:testnet", amount: "100000" }],
      });
    }
    return new Response(raw, {
      status: 200,
      headers: {
        "Content-Type": "application/json",
        "X-Encore-Digest": digest,
      },
    });
  };

  const res = await encoreFetch("https://encore402.sieralabs.com/api/fee-stats", {
    fetchImpl: okFetch,
    pay: async () => {
      payCalls += 1;
      return "bW9jay1kaXJlY3QtcGF5";
    },
  });

  assert.equal(payCalls, 1);
  assert.equal(res.status, 200);
  assert.equal(res.recovered, false);
  assert.equal(res.digestVerified, true);
  assert.equal(res.receipt, null);
  assert.deepEqual(res.data, payload);

  // Tampered digest throws EncoreRecoveryError
  const tamperedFetch = async () =>
    new Response(raw, {
      status: 200,
      headers: {
        "Content-Type": "application/json",
        "X-Encore-Digest": "0".repeat(64),
      },
    });

  await assert.rejects(
    () => encoreFetch("https://encore402.sieralabs.com/api/fee-stats", { fetchImpl: tamperedFetch }),
    (err) => err instanceof EncoreRecoveryError && err.code === "digest_mismatch"
  );
});

test("Test 6: Pinned receipt digest rejects claim swap and verifies byte-exact payload_raw", async () => {
  const rawOriginal = '{ "z": 1, "a": 2 }';
  const pinnedDigest = await computeSha256Hex(rawOriginal);
  const paymentId = "pinned-raw-bytes-test";

  // 6a: payload_raw with non-canonical whitespace/key order verifies byte-exact!
  const rawOkFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    if (u.pathname === "/api/fee-stats") {
      return jsonResponse(202, {
        status: "unknown_do_not_repay",
        payment_id: paymentId,
        payload_sha256: pinnedDigest,
      });
    }
    if (u.pathname === `/api/receipts/${paymentId}`) {
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: pinnedDigest,
        settled_tx_hash: "deadbeef".repeat(8),
      });
    }
    if (u.pathname === "/api/recovery/challenge") {
      return jsonResponse(200, {
        challenge_nonce: "n1",
        canonical_message: "msg",
        expires_at_unix: 1999999999,
      });
    }
    if (u.pathname === "/api/recovery/claim") {
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: pinnedDigest,
        settled_tx_hash: "deadbeef".repeat(8),
        payload_raw: rawOriginal,
        payload: { a: 2, z: 1 },
      });
    }
    throw new Error(`Unexpected ${url}`);
  };

  const ok = await encoreFetch("https://encore402.sieralabs.com/api/fee-stats", {
    paymentId,
    fetchImpl: rawOkFetch,
    pollIntervalMs: 5,
    pollTimeoutMs: 500,
    signChallenge: async () => "c2ln",
  });
  assert.equal(ok.digestVerified, true);
  assert.equal(ok.rawText, rawOriginal);

  // 6b: Server swaps both payload AND claimed.payload_sha256 -> rejected against pinned receipt digest!
  const swappedPayload = { evil: true };
  const swappedDigest = await computeSha256Hex(JSON.stringify(swappedPayload));
  const swapFetch = async (url) => {
    const u = new URL(String(url));
    if (u.pathname === "/api/fee-stats") {
      return jsonResponse(202, { status: "unknown_do_not_repay", payment_id: paymentId });
    }
    if (u.pathname === `/api/receipts/${paymentId}`) {
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: pinnedDigest,
      });
    }
    if (u.pathname === "/api/recovery/challenge") {
      return jsonResponse(200, {
        challenge_nonce: "n2",
        canonical_message: "msg",
        expires_at_unix: 1999999999,
      });
    }
    if (u.pathname === "/api/recovery/claim") {
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        payload_sha256: swappedDigest,
        payload: swappedPayload,
      });
    }
    throw new Error(`Unexpected ${url}`);
  };

  await assert.rejects(
    () =>
      encoreFetch("https://encore402.sieralabs.com/api/fee-stats", {
        paymentId,
        fetchImpl: swapFetch,
        pollIntervalMs: 5,
        pollTimeoutMs: 500,
        signChallenge: async () => "c2ln",
      }),
    (err) => err instanceof EncoreRecoveryError && err.code === "digest_mismatch"
  );
});

test("Test 7: Security guards (HTTPS enforcement, redirect rejection, unbound browser fetch, strict MCP envelope, unpaid 503 fail-fast)", async () => {
  // 7a: Remote HTTP rejected before calling pay()
  let payCalled = false;
  await assert.rejects(
    () =>
      encoreFetch("http://example.com/api/fee-stats", {
        fetchImpl: async () =>
          jsonResponse(402, {
            x402Version: 2,
            accepts: [{ scheme: "exact", network: "stellar:testnet", amount: "100000" }],
          }),
        pay: async () => {
          payCalled = true;
          return "sig";
        },
      }),
    (err) => err instanceof EncoreRecoveryError && err.code === "insecure_transport"
  );
  assert.equal(payCalled, false);

  // 7b: Unpaid initial 503 fails fast without entering recovery loop
  let calls = 0;
  await assert.rejects(
    () =>
      encoreFetch("https://encore402.sieralabs.com/api/fee-stats", {
        fetchImpl: async () => {
          calls += 1;
          return jsonResponse(503, { error: "upstream_unavailable" });
        },
      }),
    (err) => err instanceof EncoreRecoveryError && err.status === 503
  );
  assert.equal(calls, 1);

  // 7c: EncoreTenantClient invokes fetchImpl without `this` binding (browser window.fetch safety)
  //     and defaults empty baseUrl to production origin.
  let seenThis = "unset";
  let seenUrl = "";
  function strictBrowserFetch(url) {
    seenThis = this;
    seenUrl = String(url);
    return Promise.resolve(jsonResponse(200, { name: "Encore402" }));
  }
  const client = new EncoreTenantClient({
    baseUrl: "   ",
    fetchImpl: strictBrowserFetch,
  });
  await client.getAgentCard();
  assert.equal(seenThis, undefined, "fetchImpl must never be invoked with EncoreTenantClient as `this`");
  assert.equal(seenUrl, "https://encore402.sieralabs.com/.well-known/agent.json");

  // 7d: Invalid MCP JSON-RPC envelope (HTML or mismatched id) throws invalid_mcp_response
  const badMcpClient = new EncoreTenantClient({
    baseUrl: "https://encore402.sieralabs.com",
    fetchImpl: async () => jsonResponse(200, { jsonrpc: "2.0", id: 999, result: {} }),
  });
  await assert.rejects(
    () => badMcpClient.mcpListTools(),
    (err) => err instanceof EncoreRecoveryError && err.code === "invalid_mcp_response"
  );
});

test("Test 8: Live MCP execution tools and A2A tasks/send helpers", async () => {
  const dummyKey = ["enc", "live", "unit", "test"].join("_");
  const seen = [];
  const client = new EncoreTenantClient({
    baseUrl: "https://encore402.sieralabs.com",
    apiKey: dummyKey,
    fetchImpl: async (url, init = {}) => {
      const u = new URL(String(url));
      const body = init.body ? JSON.parse(String(init.body)) : null;
      seen.push({ path: u.pathname, auth: init.headers?.Authorization || init.headers?.authorization, body });

      if (u.pathname === "/mcp" && body?.method === "tools/call") {
        if (body.params.name === "encore_run_testnet_recovery") {
          return jsonResponse(200, {
            jsonrpc: "2.0",
            id: body.id,
            result: {
              isError: false,
              structuredContent: {
                http_status: 200,
                endpoint: body.params.arguments.endpoint,
                result: { order_a: { payment_id: "pay-live-a", settled_ledger: 6314500 }, order_b: { http_status: 409 } },
              },
            },
          });
        }
        if (body.params.name === "encore_recover_payment") {
          return jsonResponse(200, {
            jsonrpc: "2.0",
            id: body.id,
            result: {
              isError: false,
              structuredContent: {
                payment_id: body.params.arguments.payment_id,
                http_status: 409,
                verdict: "blocked_409",
              },
            },
          });
        }
      }

      if (u.pathname === "/a2a" && body?.method === "tasks/send") {
        return jsonResponse(200, {
          jsonrpc: "2.0",
          id: body.id,
          result: {
            id: "encore-a2a-live-1",
            status: { state: "completed" },
            artifacts: [
              {
                name: "encore402_testnet_recovery",
                parts: [{ kind: "data", data: { endpoint: body.params.endpoint, http_status: 200 } }],
              },
            ],
          },
        });
      }

      throw new Error(`Unexpected call: ${url}`);
    },
  });

  const runRes = await client.runTestnetRecoveryViaMcp({ endpoint: "/api/fee-stats", mode: "drop_reply" });
  assert.equal(runRes.isError, false);
  assert.equal(runRes.structuredContent.result.order_a.settled_ledger, 6314500);

  const recRes = await client.recoverPaymentViaMcp("pay-unpaid-b");
  assert.equal(recRes.structuredContent.verdict, "blocked_409");

  const a2aRes = await client.sendA2ATask({
    action: "run_testnet_recovery",
    endpoint: "/api/ledger-head",
    mode: "drop_reply",
  });
  assert.equal(a2aRes.status.state, "completed");
  assert.equal(a2aRes.artifacts[0].name, "encore402_testnet_recovery");
  assert.equal(seen.length, 3);
  assert.equal(seen[0].auth, `Bearer ${dummyKey}`);
  assert.equal(seen[2].path, "/a2a");

  // Explicit empty strings are forwarded for server validation (never silently defaulted).
  let forwardedArgs = null;
  const strictClient = new EncoreTenantClient({
    baseUrl: "https://encore402.sieralabs.com",
    apiKey: dummyKey,
    fetchImpl: async (_url, init = {}) => {
      const b = JSON.parse(String(init.body));
      forwardedArgs = b.params;
      return jsonResponse(200, { jsonrpc: "2.0", id: b.id, result: { isError: true } });
    },
  });
  await strictClient.runTestnetRecoveryViaMcp({ endpoint: "", mode: "" });
  assert.deepEqual(forwardedArgs.arguments, { endpoint: "", mode: "" });

  // A2A result: null is rejected as invalid_a2a_response.
  const nullA2aClient = new EncoreTenantClient({
    baseUrl: "https://encore402.sieralabs.com",
    fetchImpl: async (_url, init = {}) => {
      const b = JSON.parse(String(init.body));
      return jsonResponse(200, { jsonrpc: "2.0", id: b.id, result: null });
    },
  });
  await assert.rejects(
    () => nullA2aClient.sendA2ATask({ action: "x402_offer" }),
    (err) => err instanceof EncoreRecoveryError && err.code === "invalid_a2a_response"
  );
});



// ---- Paid POST /api/jobs: settle-before-compute, body-bound idempotency (profile v1) ----

const POST_JOB_BODY = JSON.stringify({ input: "hello encore", limit: 3 });

function postJob402Body(paymentId) {
  return {
    x402Version: 2,
    resource: {
      url: "https://encore402.sieralabs.com/api/jobs",
      description: "Deterministic paid job result (0.01 USDC, settle-before-compute)",
      mimeType: "application/json",
    },
    accepts: [
      {
        scheme: "exact",
        network: "stellar:testnet",
        amount: "100000",
        asset: "CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA",
        payTo: "GBOB7J5RTESTNETSELLERADDR",
        maxTimeoutSeconds: 60,
        extra: {
          areFeesSponsored: true,
          extensions: {
            idempotency: {
              profile: "stellar-x402-idempotency-v1",
              executionMode: "settle_before_compute",
              paymentIdHeader: "X-Payment-Id",
              idempotencyKeyHeader: "Idempotency-Key",
              fingerprint: "sha256-canonical-v2",
              bodyLimitBytes: 131072,
              computeUnits: 64,
            },
          },
        },
      },
    ],
  };
}

test("Paid POST: Idempotency-Key alias + exact-byte replay across 402 -> pay -> 200 with compute_count 1", async () => {
  const paymentId = "post-idem-alias-test-1";
  const jobResult = { job_id: "job_abc", status: "completed", compute_count: 1 };
  const resultBody = JSON.stringify(jobResult);
  const resultDigest = await computeSha256Hex(resultBody);
  const paidRequests = [];
  let payCalls = 0;
  const events = [];

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};

    if (method === "POST" && u.pathname === "/api/jobs") {
      paidRequests.push({
        body: String(init.body ?? ""),
        contentType: headers["Content-Type"] || null,
        paymentId: headers["X-Payment-Id"] || null,
        idempotencyKey: headers["Idempotency-Key"] || null,
        signature: headers["PAYMENT-SIGNATURE"] || null,
      });

      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, postJob402Body(paymentId));
      }
      return jsonResponse(200, jobResult, { "X-Encore-Digest": resultDigest });
    }
    throw new Error(`unexpected request ${method} ${u.pathname}`);
  };

  const result = await encorePaidPost("https://encore402.sieralabs.com/api/jobs", {
    json: { input: "hello encore", limit: 3 },
    paymentId,
    pay: () => {
      payCalls += 1;
      return "bW9jay14NDAyLXNpZ25hdHVyZQ==";
    },
    fetchImpl: mockFetch,
    onEvent: (event) => events.push(event),
  });

  assert.equal(payCalls, 1);
  assert.equal(paidRequests.length, 2);
  for (const req of paidRequests) {
    assert.equal(req.body, POST_JOB_BODY, "exact body bytes must be replayed");
    assert.equal(req.contentType, "application/json");
    assert.equal(req.paymentId, paymentId);
    assert.equal(req.idempotencyKey, paymentId, "Idempotency-Key must alias X-Payment-Id");
  }
  assert.equal(paidRequests[1].signature, "bW9jay14NDAyLXNpZ25hdHVyZQ==");
  assert.equal(result.status, 200);
  assert.equal(result.paymentId, paymentId);
  assert.equal(result.digestVerified, true);
  assert.deepEqual(result.data, jobResult);
  assert.ok(events.some((e) => e.type === "paid_ok" && e.digestVerified === true));
});

test("Paid POST: 202 unknown_do_not_repay -> receipt paid_pending_execution -> paid claim returns byte-identical result without repaying", async () => {
  const paymentId = "post-sbc-drop-test-1";
  const originalPayload = { job_id: "job_abc", status: "completed", compute_count: 1 };
  const payloadSha256 = await computeSha256Hex(JSON.stringify(originalPayload));
  let payCalls = 0;
  let signCalls = 0;
  let receiptPolls = 0;

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};

    if (method === "POST" && u.pathname === "/api/jobs") {
      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, postJob402Body(paymentId));
      }
      return jsonResponse(202, {
        status: "unknown_do_not_repay",
        message: "Settlement status unknown — do not pay again",
        payment_id: paymentId,
        payload_sha256: payloadSha256,
        compute_count: 0,
        execution_mode: "settle_before_compute",
      });
    }

    if (method === "GET" && u.pathname === `/api/receipts/${paymentId}`) {
      receiptPolls += 1;
      if (receiptPolls === 1) {
        return jsonResponse(200, {
          payment_id: paymentId,
          status: "paid_pending_execution",
          execution_mode: "settle_before_compute",
          compute_count: 0,
          settled_tx_hash: "4c585674613b4768a485b47eced087f6e0640380c2bd8f9b5bb0293a9a00366f",
          settled_ledger: 6303650,
        });
      }
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        execution_mode: "settle_before_compute",
        compute_count: 1,
        payload_sha256: payloadSha256,
        settled_tx_hash: "4c585674613b4768a485b47eced087f6e0640380c2bd8f9b5bb0293a9a00366f",
        settled_ledger: 6303650,
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/challenge") {
      return jsonResponse(200, {
        payment_id: paymentId,
        nonce: "c4f3a1d2b5e6978031fa4c2b8d7e6f5012a3b4c5d6e7f8091a2b3c4d5e6f7081",
        issued_at: "2026-12-22T00:00:00Z",
        expires_at: "2026-12-22T00:05:00Z",
        canonical_message: `encore402 recovery v1\npayment_id: ${paymentId}\nnonce: c4f3a1d2b5e6978031fa4c2b8d7e6f5012a3b4c5d6e7f8091a2b3c4d5e6f7081`,
      });
    }

    if (method === "POST" && u.pathname === "/api/recovery/claim") {
      return jsonResponse(200, {
        payment_id: paymentId,
        status: "paid",
        compute_count: 1,
        payload: originalPayload,
        payload_sha256: payloadSha256,
        payload_raw: JSON.stringify(originalPayload),
        settled_tx_hash: "4c585674613b4768a485b47eced087f6e0640380c2bd8f9b5bb0293a9a00366f",
        settled_ledger: 6303650,
      });
    }

    throw new Error(`unexpected request ${method} ${u.pathname}`);
  };

  const result = await encorePaidPost("https://encore402.sieralabs.com/api/jobs", {
    json: { input: "hello encore", limit: 3 },
    idempotencyKey: paymentId,
    pay: () => {
      payCalls += 1;
      return "bW9jay14NDAyLXNpZ25hdHVyZQ==";
    },
    signChallenge: () => {
      signCalls += 1;
      return "c2lnbmVkLWNoYWxsZW5nZQ==";
    },
    fetchImpl: mockFetch,
  });

  assert.equal(payCalls, 1, "pay() must be called exactly once");
  assert.equal(signCalls, 1);
  assert.equal(result.recovered, true);
  assert.equal(result.computeCount, 1);
  assert.deepEqual(result.data, originalPayload);
  assert.equal(result.digestVerified, true);
});

test("Paid POST: 422 idempotency_key_reuse fails fast without repaying; local paymentId/idempotencyKey mismatch rejected", async () => {
  const paymentId = "post-reuse-422-test-1";
  let payCalls = 0;

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};
    if (method === "POST" && u.pathname === "/api/jobs") {
      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, postJob402Body(paymentId));
      }
      return jsonResponse(422, {
        error: "idempotency_key_reuse",
        message: "Idempotency key was already used with a different request fingerprint",
        payment_id: paymentId,
        do_not_repay: true,
        body_mismatch: true,
        stored_request_fingerprint: "aa".repeat(32),
        request_fingerprint: "bb".repeat(32),
      });
    }
    throw new Error(`unexpected request ${method} ${u.pathname}`);
  };

  await assert.rejects(
    () =>
      encorePaidPost("https://encore402.sieralabs.com/api/jobs", {
        json: { different: "body" },
        paymentId,
        pay: () => {
          payCalls += 1;
          return "bW9jay14NDAyLXNpZ25hdHVyZQ==";
        },
        fetchImpl: mockFetch,
      }),
    (err) =>
      err instanceof EncoreRecoveryError &&
      err.code === "idempotency_key_reuse" &&
      err.status === 422 &&
      err.details?.body_mismatch === true
  );
  assert.equal(payCalls, 1, "pay() must not be called a second time");

  await assert.rejects(
    () =>
      encorePaidPost("https://encore402.sieralabs.com/api/jobs", {
        json: { a: 1 },
        paymentId: "key-one",
        idempotencyKey: "key-two",
        fetchImpl: mockFetch,
      }),
    (err) => err instanceof EncoreRecoveryError && err.code === "idempotency_key_mismatch"
  );
});

test("Paid POST: 502 paid_upstream_failed replays the identical signed request without a second pay() or settle", async () => {
  const paymentId = "post-upstream-fail-test-1";
  const jobResult = { job_id: "job_abc", status: "completed", compute_count: 1 };
  const resultBody = JSON.stringify(jobResult);
  const resultDigest = await computeSha256Hex(resultBody);
  let payCalls = 0;
  const signedRequests = [];

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};

    if (method === "POST" && u.pathname === "/api/jobs") {
      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, postJob402Body(paymentId));
      }
      signedRequests.push({
        body: String(init.body ?? ""),
        signature: headers["PAYMENT-SIGNATURE"],
        paymentId: headers["X-Payment-Id"],
        idempotencyKey: headers["Idempotency-Key"],
      });
      if (signedRequests.length === 1) {
        return jsonResponse(502, {
          error: "paid_upstream_failed",
          message: "Payment settled but upstream execution failed. Do not repay; replay the identical request with the same idempotency key.",
          payment_id: paymentId,
          paid: true,
          do_not_repay: true,
          retryable: true,
          execution_mode: "settle_before_compute",
        });
      }
      return jsonResponse(200, jobResult, { "X-Encore-Digest": resultDigest });
    }
    throw new Error(`unexpected request ${method} ${u.pathname}`);
  };

  const result = await encorePaidPost("https://encore402.sieralabs.com/api/jobs", {
    json: { input: "hello encore", limit: 3 },
    paymentId,
    pay: () => {
      payCalls += 1;
      return "bW9jay14NDAyLXNpZ25hdHVyZQ==";
    },
    fetchImpl: mockFetch,
  });

  assert.equal(payCalls, 1, "upstream-failure replay must never call pay() again");
  assert.equal(signedRequests.length, 2);
  assert.deepEqual(signedRequests[0], signedRequests[1], "replay must reuse the exact signed request");
  assert.equal(result.status, 200);
  assert.deepEqual(result.data, jobResult);
});

test("Paid POST: 409 reservation_in_flight fails fast without repaying; unsupported method rejected locally", async () => {
  const paymentId = "post-conflict-409-test-1";
  let payCalls = 0;

  const mockFetch = async (url, init = {}) => {
    const u = new URL(String(url));
    const method = (init.method || "GET").toUpperCase();
    const headers = init.headers || {};
    if (method === "POST" && u.pathname === "/api/jobs") {
      if (!headers["PAYMENT-SIGNATURE"]) {
        return jsonResponse(402, postJob402Body(paymentId));
      }
      return jsonResponse(409, {
        error: "reservation_in_flight",
        message: "An identical request is already being processed",
        payment_id: paymentId,
        do_not_repay: true,
      });
    }
    throw new Error(`unexpected request ${method} ${u.pathname}`);
  };

  await assert.rejects(
    () =>
      encorePaidPost("https://encore402.sieralabs.com/api/jobs", {
        json: { input: "hello encore", limit: 3 },
        paymentId,
        pay: () => {
          payCalls += 1;
          return "bW9jay14NDAyLXNpZ25hdHVyZQ==";
        },
        fetchImpl: mockFetch,
      }),
    (err) =>
      err instanceof EncoreRecoveryError &&
      err.code === "reservation_in_flight" &&
      err.status === 409
  );
  assert.equal(payCalls, 1);

  await assert.rejects(
    () =>
      encoreFetch("https://encore402.sieralabs.com/api/jobs", {
        method: "DELETE",
        fetchImpl: mockFetch,
      }),
    (err) => err instanceof EncoreRecoveryError && err.code === "unsupported_method"
  );
});
