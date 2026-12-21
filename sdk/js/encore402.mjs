/**
 * Encore402 Zero-Dependency ESM SDK
 * Deterministic, zero-txHash recovery client for Stellar x402 v2 Exact paid APIs.
 * Works identically in browsers, Node.js 20+, Deno, Bun, and Cloudflare Workers.
 */

export const ENCORE402_SDK_VERSION = "0.1.0";

const DEFAULT_BASE_URL = "https://encore402.sieralabs.com";
const DEFAULT_POLL_INTERVAL_MS = 1500;
const DEFAULT_POLL_TIMEOUT_MS = 45000;
const RECOVERY_TRIGGER_STATUSES = new Set([202, 502, 503, 504]);
const TERMINAL_FAILED_STATUSES = new Set(["failed", "expired", "escalated"]);

/**
 * Typed error raised when Encore402 recovery, digest verification, or tenant API calls fail.
 */
export class EncoreRecoveryError extends Error {
  /**
   * @param {string} message
   * @param {{ code?: string, status?: number | null, details?: unknown }} [options]
   */
  constructor(message, { code = "encore_recovery_error", status = null, details = null } = {}) {
    super(message);
    this.name = "EncoreRecoveryError";
    this.code = code;
    this.status = status;
    this.details = details;
  }
}

/**
 * Computes lowercase hexadecimal SHA-256 digest using Web Crypto (`globalThis.crypto.subtle`).
 * Supports UTF-8 strings, `Uint8Array`, `ArrayBuffer`, and `ArrayBufferView`.
 *
 * @param {string | Uint8Array | ArrayBuffer | ArrayBufferView} input
 * @returns {Promise<string>}
 */
export async function computeSha256Hex(input) {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) {
    throw new EncoreRecoveryError("Web Crypto API (crypto.subtle) is not available in this runtime", {
      code: "crypto_unavailable",
    });
  }

  let bytes;
  if (typeof input === "string") {
    bytes = new TextEncoder().encode(input);
  } else if (input instanceof Uint8Array) {
    bytes = input;
  } else if (input instanceof ArrayBuffer) {
    bytes = new Uint8Array(input);
  } else if (ArrayBuffer.isView(input)) {
    bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
  } else {
    throw new TypeError("computeSha256Hex expects a string, Uint8Array, ArrayBuffer, or ArrayBufferView");
  }

  const digestBuf = await subtle.digest("SHA-256", bytes);
  const digestBytes = new Uint8Array(digestBuf);
  let hex = "";
  for (let i = 0; i < digestBytes.length; i += 1) {
    hex += digestBytes[i].toString(16).padStart(2, "0");
  }
  return hex;
}

/**
 * @param {string} urlString
 * @param {string} contextLabel
 */
function assertSecureCredentialUrl(urlString, contextLabel) {
  let parsed;
  try {
    parsed = new URL(urlString);
  } catch {
    throw new EncoreRecoveryError(`Invalid URL for ${contextLabel}: ${urlString}`, {
      code: "invalid_url",
    });
  }

  if (parsed.protocol === "https:") {
    return;
  }
  if (parsed.protocol === "http:") {
    const host = parsed.hostname.toLowerCase();
    if (host === "localhost" || host === "127.0.0.1" || host === "[::1]" || host === "::1") {
      return;
    }
  }
  throw new EncoreRecoveryError(
    `Refusing to send credentials over insecure protocol "${parsed.protocol}" to remote host "${parsed.hostname}" (${contextLabel})`,
    {
      code: "insecure_transport",
    }
  );
}

/**
 * @param {Response} response
 * @returns {boolean}
 */
function isRedirectResponse(response) {
  if (!response) return false;
  if (response.type === "opaqueredirect") return true;
  return response.status >= 300 && response.status < 400;
}

/**
 * Invokes fetch as a standalone function so browser `window.fetch` never receives
 * a class instance as `this` (which throws `TypeError: Illegal invocation`).
 *
 * @param {typeof fetch} fetchFn
 * @param {string} input
 * @param {RequestInit} [init]
 * @returns {Promise<Response>}
 */
function callFetch(fetchFn, input, init) {
  return fetchFn(input, init);
}

/**
 * @param {HeadersInit | undefined} input
 * @returns {Record<string, string>}
 */
function normalizeHeaders(input) {
  const out = {};
  if (!input) return out;
  if (typeof Headers !== "undefined" && input instanceof Headers) {
    input.forEach((value, key) => {
      out[key] = value;
    });
    return out;
  }
  if (Array.isArray(input)) {
    for (const [key, value] of input) {
      out[String(key)] = String(value);
    }
    return out;
  }
  for (const [key, value] of Object.entries(input)) {
    if (value !== undefined && value !== null) {
      out[key] = String(value);
    }
  }
  return out;
}

/**
 * Merges headers case-insensitively while preserving canonical casing from overrides.
 *
 * @param {Record<string, string>} base
 * @param {Record<string, string>} overrides
 * @returns {Record<string, string>}
 */
function mergeHeaders(base, overrides) {
  const overrideLower = new Set(Object.keys(overrides).map((k) => k.toLowerCase()));
  const merged = {};
  for (const [key, value] of Object.entries(base)) {
    if (!overrideLower.has(key.toLowerCase())) {
      merged[key] = value;
    }
  }
  for (const [key, value] of Object.entries(overrides)) {
    if (value !== undefined && value !== null) {
      merged[key] = String(value);
    }
  }
  return merged;
}

/**
 * @param {unknown} candidate
 * @returns {boolean}
 */
function isValidPaymentRequired(candidate) {
  return Boolean(
    candidate &&
      typeof candidate === "object" &&
      Array.isArray(candidate.accepts) &&
      candidate.accepts.length > 0
  );
}

/**
 * @param {string} text
 * @returns {{ ok: boolean, value: any }}
 */
function tryParseJson(text) {
  if (typeof text !== "string" || text.trim() === "") {
    return { ok: false, value: null };
  }
  try {
    return { ok: true, value: JSON.parse(text) };
  } catch {
    return { ok: false, value: null };
  }
}

/**
 * @param {string} b64
 * @returns {string | null}
 */
function decodeBase64Utf8(b64) {
  try {
    if (typeof globalThis.atob === "function") {
      const binary = globalThis.atob(b64);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) {
        bytes[i] = binary.charCodeAt(i);
      }
      return new TextDecoder().decode(bytes);
    }
    if (typeof Buffer !== "undefined") {
      return Buffer.from(b64, "base64").toString("utf8");
    }
  } catch {
    return null;
  }
  return null;
}

/**
 * @param {Response} response
 * @returns {Promise<{ rawText: string, json: any }>}
 */
async function readResponseBody(response) {
  const rawText = await response.text();
  const parsed = tryParseJson(rawText);
  return { rawText, json: parsed.ok ? parsed.value : null };
}

/**
 * @param {Response} response
 * @param {string} paymentId
 * @returns {Promise<{ status: 200, paymentId: string, recovered: false, data: any, rawText: string, digestVerified: boolean, receipt: null }>}
 */
async function buildDirectOkResult(response, paymentId) {
  const { rawText, json } = await readResponseBody(response);
  const expectedDigest = response.headers?.get("x-encore-digest")?.trim().toLowerCase() || null;

  let digestVerified = false;
  if (expectedDigest) {
    const actualDigest = await computeSha256Hex(rawText);
    if (actualDigest !== expectedDigest) {
      throw new EncoreRecoveryError(
        `Response X-Encore-Digest mismatch for payment ${paymentId}`,
        {
          code: "digest_mismatch",
          status: 200,
          details: { paymentId, expected: expectedDigest, actual: actualDigest },
        }
      );
    }
    digestVerified = true;
  }

  return {
    status: 200,
    paymentId,
    recovered: false,
    data: json !== null ? json : rawText,
    rawText,
    digestVerified,
    receipt: null,
  };
}

/**
 * @param {number} ms
 * @returns {Promise<void>}
 */
function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, Math.max(0, ms)));
}

/**
 * Generates a stable idempotent payment identifier.
 * @returns {string}
 */
function generatePaymentId() {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return globalThis.crypto.randomUUID();
  }
  const bytes = new Uint8Array(16);
  if (globalThis.crypto?.getRandomValues) {
    globalThis.crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i += 1) {
      bytes[i] = Math.floor(Math.random() * 256);
    }
  }
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return `enc-${hex}`;
}

/**
 * Executes a drop-in Encore402 x402 paid request (`GET` compute-before-settle or `POST`
 * settle-before-compute) with deterministic zero-repay recovery.
 *
 * Guarantees:
 * - `pay()` is invoked **at most once** per `encoreFetch()` call.
 * - The exact request method, content-type and body bytes are reused on every retry
 *   (`encore402.request.v2` exact-byte rule).
 * - On `202 Accepted` (`unknown_do_not_repay` / `execution_pending`) or `502`/`503`/`504`
 *   (except explicit `paid_upstream_failed`, which replays the identical request without
 *   repaying) or transport drop after paying, automatically polls `GET /api/receipts/{paymentId}`,
 *   requests a single-use Ed25519 challenge, calls `signChallenge()`, claims the exact escrowed
 *   bytes, and verifies SHA-256 locally.
 * - `Idempotency-Key` is sent as an alias of `X-Payment-Id` with the same value.
 *
 * @param {string | URL} url
 * @param {{
 *   method?: string,
 *   body?: BodyInit | string,
 *   json?: unknown,
 *   contentType?: string,
 *   paymentId?: string,
 *   idempotencyKey?: string,
 *   pay?: (requirements: any, context: { paymentId: string }) => Promise<string> | string,
 *   signChallenge?: (canonicalMessage: string, challenge: any) => Promise<string> | string,
 *   fetchImpl?: typeof fetch,
 *   headers?: HeadersInit,
 *   pollIntervalMs?: number,
 *   pollTimeoutMs?: number,
 *   baseUrl?: string,
 *   onEvent?: (event: Record<string, any>) => void,
 * }} [options]
 */
export async function encoreFetch(url, options = {}) {
  const {
    method: providedMethod = "GET",
    body: providedBody,
    json: providedJson,
    contentType: providedContentType,
    paymentId: providedPaymentId,
    idempotencyKey: providedIdempotencyKey,
    pay,
    signChallenge,
    fetchImpl = globalThis.fetch,
    headers = {},
    pollIntervalMs = DEFAULT_POLL_INTERVAL_MS,
    pollTimeoutMs = DEFAULT_POLL_TIMEOUT_MS,
    baseUrl,
    onEvent,
  } = options;

  if (typeof fetchImpl !== "function") {
    throw new EncoreRecoveryError("No fetch implementation available (pass options.fetchImpl)", {
      code: "missing_fetch",
    });
  }

  const normalizedProvidedPaymentId =
    typeof providedPaymentId === "string" && providedPaymentId.trim().length > 0
      ? providedPaymentId.trim()
      : null;
  const normalizedIdempotencyKey =
    typeof providedIdempotencyKey === "string" && providedIdempotencyKey.trim().length > 0
      ? providedIdempotencyKey.trim()
      : null;
  if (
    normalizedProvidedPaymentId &&
    normalizedIdempotencyKey &&
    normalizedProvidedPaymentId !== normalizedIdempotencyKey
  ) {
    throw new EncoreRecoveryError("options.paymentId and options.idempotencyKey must match when both are provided", {
      code: "idempotency_key_mismatch",
      status: 400,
    });
  }

  const method = String(providedMethod || "GET").toUpperCase();
  if (method !== "GET" && method !== "POST") {
    throw new EncoreRecoveryError(`Unsupported HTTP method "${method}" (expected GET or POST)`, {
      code: "unsupported_method",
      status: 400,
    });
  }

  let requestBody;
  let inferredContentType = null;
  if (providedJson !== undefined) {
    requestBody = JSON.stringify(providedJson);
    inferredContentType = "application/json";
  } else if (providedBody !== undefined && providedBody !== null) {
    if (typeof providedBody === "string" || providedBody instanceof Uint8Array || ArrayBuffer.isView(providedBody)) {
      requestBody = providedBody;
    } else if (providedBody instanceof ArrayBuffer) {
      requestBody = new Uint8Array(providedBody);
    } else {
      requestBody = JSON.stringify(providedBody);
      inferredContentType = "application/json";
    }
  }
  if (typeof providedContentType === "string" && providedContentType.trim().length > 0) {
    inferredContentType = providedContentType.trim();
  }

  const parsedUrl = new URL(String(url));
  const origin =
    typeof baseUrl === "string" && baseUrl.trim().length > 0
      ? baseUrl.trim().replace(/\/+$/, "")
      : parsedUrl.origin;
  const paymentId =
    normalizedProvidedPaymentId || normalizedIdempotencyKey || generatePaymentId();

  const safePollIntervalMs =
    typeof pollIntervalMs === "number" && Number.isFinite(pollIntervalMs) && pollIntervalMs >= 0
      ? pollIntervalMs
      : DEFAULT_POLL_INTERVAL_MS;
  const safePollTimeoutMs =
    typeof pollTimeoutMs === "number" && Number.isFinite(pollTimeoutMs) && pollTimeoutMs >= 0
      ? pollTimeoutMs
      : DEFAULT_POLL_TIMEOUT_MS;

  const emit = (type, extra = {}) => {
    if (typeof onEvent === "function") {
      try {
        const cloned =
          extra && typeof extra === "object" && extra.receipt && typeof extra.receipt === "object"
            ? { ...extra, receipt: { ...extra.receipt } }
            : { ...extra };
        Promise.resolve(onEvent({ type, paymentId, ...cloned })).catch(() => {
          // Async observability callbacks must never break protocol recovery.
        });
      } catch {
        // Synchronous observability callbacks must never break protocol recovery.
      }
    }
  };

  const baseHeaders = normalizeHeaders(headers);
  const hasContentTypeHeader = Object.keys(baseHeaders).some(
    (key) => key.toLowerCase() === "content-type"
  );
  if (inferredContentType && !hasContentTypeHeader) {
    baseHeaders["Content-Type"] = inferredContentType;
  }
  const initialHeaders = mergeHeaders(baseHeaders, {
    "X-Payment-Id": paymentId,
    "Idempotency-Key": paymentId,
  });
  const requestInitBase = {
    method,
    ...(requestBody !== undefined ? { body: requestBody } : {}),
  };

  emit("request_start", { url: parsedUrl.toString(), method });

  const initialResp = await callFetch(fetchImpl, parsedUrl.toString(), {
    ...requestInitBase,
    headers: initialHeaders,
  });

  if (initialResp.status === 200) {
    const result = await buildDirectOkResult(initialResp, paymentId);
    emit("direct_ok", { digestVerified: result.digestVerified });
    return result;
  }

  let shouldRecover = false;
  let recoveryTriggerStatus = initialResp.status;
  let initialPinnedDigest = null;

  if (initialResp.status === 402) {
    const { rawText, json } = await readResponseBody(initialResp);
    let requirements = isValidPaymentRequired(json) ? json : null;
    if (!requirements) {
      const headerReq = initialResp.headers?.get("payment-required");
      if (headerReq) {
        const decoded = decodeBase64Utf8(headerReq.trim());
        const parsed = decoded ? tryParseJson(decoded) : { ok: false, value: null };
        if (parsed.ok && isValidPaymentRequired(parsed.value)) {
          requirements = parsed.value;
        }
      }
    }
    if (!requirements) {
      throw new EncoreRecoveryError("HTTP 402 response did not contain valid PaymentRequired JSON", {
        code: "invalid_payment_required",
        status: 402,
        details: { rawText },
      });
    }

    if (typeof pay !== "function") {
      throw new EncoreRecoveryError("HTTP 402 Payment Required received but options.pay was not provided", {
        code: "missing_pay_handler",
        status: 402,
        details: requirements,
      });
    }

    // Refuse to send PAYMENT-SIGNATURE over cleartext HTTP to remote hosts (CWE-319).
    assertSecureCredentialUrl(parsedUrl.toString(), "x402 paid request");

    emit("payment_required", { requirements });

    // Strict invariant: pay() is invoked ONCE and NEVER retried on ambiguous/dropped replies.
    const paymentSignature = await pay(requirements, { paymentId });
    if (typeof paymentSignature !== "string" || paymentSignature.trim().length === 0) {
      throw new EncoreRecoveryError("options.pay() must return a non-empty base64 PAYMENT-SIGNATURE string", {
        code: "invalid_payment_signature",
        status: 402,
      });
    }

    emit("payment_submitted", { url: parsedUrl.toString() });

    let paidResp = null;
    try {
      paidResp = await callFetch(fetchImpl, parsedUrl.toString(), {
        ...requestInitBase,
        redirect: "manual",
        headers: mergeHeaders(baseHeaders, {
          "X-Payment-Id": paymentId,
          "Idempotency-Key": paymentId,
          "PAYMENT-SIGNATURE": paymentSignature.trim(),
        }),
      });
    } catch (networkErr) {
      // Transport dropped after payment submission — NEVER repay; enter deterministic recovery.
      emit("transport_drop", {
        error: networkErr instanceof Error ? networkErr.message : String(networkErr),
      });
      shouldRecover = true;
      recoveryTriggerStatus = 0;
    }

    if (paidResp) {
      if (isRedirectResponse(paidResp)) {
        throw new EncoreRecoveryError(
          `Paid request received unexpected HTTP ${paidResp.status} redirect; refusing to follow redirect with PAYMENT-SIGNATURE`,
          {
            code: "unexpected_redirect",
            status: paidResp.status,
            details: { location: paidResp.headers?.get("location") || null },
          }
        );
      }

      if (paidResp.status === 200) {
        try {
          const result = await buildDirectOkResult(paidResp, paymentId);
          emit("paid_ok", { digestVerified: result.digestVerified });
          return result;
        } catch (bodyErr) {
          if (bodyErr instanceof EncoreRecoveryError) {
            throw bodyErr;
          }
          // Body stream interrupted after settlement — enter deterministic recovery without repaying.
          emit("transport_drop", {
            error: bodyErr instanceof Error ? bodyErr.message : String(bodyErr),
          });
          shouldRecover = true;
          recoveryTriggerStatus = 0;
        }
      } else if (paidResp.status === 502) {
        // `paid_upstream_failed` means the payment settled but compute failed:
        // replaying the identical request retries execution without a second settlement.
        let body = { rawText: "", json: null };
        try {
          body = await readResponseBody(paidResp);
        } catch {
          // Truncated 502 body still replays the identical request.
        }
        if (body.json?.error === "paid_upstream_failed") {
          emit("paid_upstream_failed", { body: body.json });
          emit("request_retry_same_key", { status: 502, reason: "paid_upstream_failed" });
          let retryResp = null;
          try {
            retryResp = await callFetch(fetchImpl, parsedUrl.toString(), {
              ...requestInitBase,
              redirect: "manual",
              headers: mergeHeaders(baseHeaders, {
                "X-Payment-Id": paymentId,
                "Idempotency-Key": paymentId,
                "PAYMENT-SIGNATURE": paymentSignature.trim(),
              }),
            });
          } catch (retryNetworkErr) {
            emit("transport_drop", {
              error: retryNetworkErr instanceof Error ? retryNetworkErr.message : String(retryNetworkErr),
            });
            shouldRecover = true;
            recoveryTriggerStatus = 0;
          }
          if (retryResp) {
            if (retryResp.status === 200) {
              const result = await buildDirectOkResult(retryResp, paymentId);
              emit("paid_ok", { digestVerified: result.digestVerified, replayed: true });
              return result;
            }
            if (RECOVERY_TRIGGER_STATUSES.has(retryResp.status)) {
              let retryBody = { rawText: "", json: null };
              try {
                retryBody = await readResponseBody(retryResp);
              } catch {
                // Truncated retry body still enters deterministic recovery.
              }
              if (typeof retryBody.json?.payload_sha256 === "string" && retryBody.json.payload_sha256.trim()) {
                initialPinnedDigest = retryBody.json.payload_sha256.trim().toLowerCase();
              }
              emit("recovery_triggered", {
                status: retryResp.status,
                body: retryBody.json ?? retryBody.rawText,
              });
              shouldRecover = true;
              recoveryTriggerStatus = retryResp.status;
            } else {
              const retryError = await readResponseBody(retryResp);
              throw new EncoreRecoveryError(
                retryError.json?.message ||
                  retryError.json?.error ||
                  `Paid execution retry failed with HTTP ${retryResp.status}`,
                {
                  code: retryError.json?.error || "paid_request_failed",
                  status: retryResp.status,
                  details: retryError.json ?? retryError.rawText,
                }
              );
            }
          }
        } else {
          throw new EncoreRecoveryError(
            body.json?.message || body.json?.error || `Paid request failed with HTTP 502`,
            {
              code: body.json?.error || "paid_request_failed",
              status: 502,
              details: body.json ?? body.rawText,
            }
          );
        }
      } else if (RECOVERY_TRIGGER_STATUSES.has(paidResp.status)) {
        let body = { rawText: "", json: null };
        try {
          body = await readResponseBody(paidResp);
        } catch {
          // Truncated error body still triggers recovery without repaying.
        }
        if (typeof body.json?.payload_sha256 === "string" && body.json.payload_sha256.trim()) {
          initialPinnedDigest = body.json.payload_sha256.trim().toLowerCase();
        }
        emit("recovery_triggered", {
          status: paidResp.status,
          body: body.json ?? body.rawText,
        });
        shouldRecover = true;
        recoveryTriggerStatus = paidResp.status;
      } else if (paidResp.status === 409) {
        const body = await readResponseBody(paidResp);
        if (body.json?.error === "already_paid_use_recovery") {
          emit("recovery_triggered", { status: 409, body: body.json });
          shouldRecover = true;
          recoveryTriggerStatus = 409;
        } else {
          throw new EncoreRecoveryError(
            body.json?.message || "Paid request rejected with 409 Conflict",
            {
              code: body.json?.error || "request_conflict",
              status: 409,
              details: body.json ?? body.rawText,
            }
          );
        }
      } else {
        const body = await readResponseBody(paidResp);
        throw new EncoreRecoveryError(
          body.json?.message || body.json?.error || `Paid request failed with HTTP ${paidResp.status}`,
          {
            code: body.json?.error || "paid_request_failed",
            status: paidResp.status,
            details: body.json ?? body.rawText,
          }
        );
      }
    }
  } else if (initialResp.status === 202) {
    // Explicit 202 Accepted (unknown_do_not_repay) for an existing X-Payment-Id enters recovery.
    // Unpaid 502/503/504 responses before payment submission fail fast instead of polling forever.
    const body = await readResponseBody(initialResp);
    if (typeof body.json?.payload_sha256 === "string" && body.json.payload_sha256.trim()) {
      initialPinnedDigest = body.json.payload_sha256.trim().toLowerCase();
    }
    emit("recovery_triggered", {
      status: initialResp.status,
      body: body.json ?? body.rawText,
    });
    shouldRecover = true;
    recoveryTriggerStatus = initialResp.status;
  } else {
    const body = await readResponseBody(initialResp);
    throw new EncoreRecoveryError(
      body.json?.message || body.json?.error || `Request failed with HTTP ${initialResp.status}`,
      {
        code: body.json?.error || "unexpected_http_status",
        status: initialResp.status,
        details: body.json ?? body.rawText,
      }
    );
  }

  if (!shouldRecover) {
    throw new EncoreRecoveryError("Unreachable recovery state", { code: "internal_state_error" });
  }

  // Deterministic recovery loop — NEVER calls pay() again.
  emit("recovery_loop_start", { triggerStatus: recoveryTriggerStatus });

  const receiptUrl = `${origin}/api/receipts/${encodeURIComponent(paymentId)}`;
  const deadline = Date.now() + safePollTimeoutMs;
  let receipt = null;

  while (true) {
    let pollResp = null;
    const pollBudgetMs = Math.max(1, deadline - Date.now());
    const pollInit = {
      method: "GET",
      headers: { Accept: "application/json" },
    };
    if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
      pollInit.signal = AbortSignal.timeout(pollBudgetMs);
    }

    try {
      pollResp = await callFetch(fetchImpl, receiptUrl, pollInit);
    } catch (pollErr) {
      emit("receipt_poll_retry", {
        reason: pollErr instanceof Error ? pollErr.message : String(pollErr),
      });
    }

    if (pollResp) {
      if (pollResp.status === 200) {
        const { json, rawText } = await readResponseBody(pollResp);
        if (!json || typeof json !== "object") {
          throw new EncoreRecoveryError("Receipt endpoint returned non-JSON body", {
            code: "invalid_receipt_response",
            status: 200,
            details: { rawText },
          });
        }
        receipt = json;
        emit("receipt_polled", { status: receipt.status, receipt });

        if (receipt.status === "paid") {
          break;
        }
        if (TERMINAL_FAILED_STATUSES.has(receipt.status)) {
          throw new EncoreRecoveryError(
            `Receipt ${paymentId} entered terminal status "${receipt.status}"${
              receipt.last_error ? `: ${receipt.last_error}` : ""
            }`,
            {
              code: `receipt_${receipt.status}`,
              status: 409,
              details: receipt,
            }
          );
        }
      } else if (pollResp.status === 409) {
        const body = await readResponseBody(pollResp);
        throw new EncoreRecoveryError(
          body.json?.message || "Receipt poll returned 409 Conflict",
          {
            code: body.json?.error || "recovery_conflict",
            status: 409,
            details: body.json ?? body.rawText,
          }
        );
      } else if (pollResp.status !== 404 && !RECOVERY_TRIGGER_STATUSES.has(pollResp.status)) {
        const body = await readResponseBody(pollResp);
        throw new EncoreRecoveryError(
          body.json?.message || `Receipt poll failed with HTTP ${pollResp.status}`,
          {
            code: body.json?.error || "receipt_poll_failed",
            status: pollResp.status,
            details: body.json ?? body.rawText,
          }
        );
      }
    }

    const remainingMs = deadline - Date.now();
    if (remainingMs <= 0) {
      throw new EncoreRecoveryError(
        `Timed out after ${safePollTimeoutMs}ms waiting for payment ${paymentId} to reconcile as paid`,
        {
          code: "recovery_poll_timeout",
          status: 408,
          details: { paymentId, lastReceipt: receipt },
        }
      );
    }

    await sleep(Math.min(safePollIntervalMs, remainingMs));
  }

  // Step 2: Request single-use Ed25519 ownership challenge.
  const challengeResp = await callFetch(fetchImpl, `${origin}/api/recovery/challenge`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json",
    },
    body: JSON.stringify({ payment_id: paymentId }),
  });

  const challengeBody = await readResponseBody(challengeResp);
  if (!challengeResp.ok || !challengeBody.json) {
    throw new EncoreRecoveryError(
      challengeBody.json?.message || `Recovery challenge failed with HTTP ${challengeResp.status}`,
      {
        code: challengeBody.json?.error || "recovery_challenge_failed",
        status: challengeResp.status,
        details: challengeBody.json ?? challengeBody.rawText,
      }
    );
  }

  const challenge = challengeBody.json;
  emit("challenge_received", {
    challengeNonce: challenge.challenge_nonce,
    expiresAtUnix: challenge.expires_at_unix,
  });

  if (typeof signChallenge !== "function") {
    throw new EncoreRecoveryError(
      "Receipt is paid and ready for recovery, but options.signChallenge was not provided",
      {
        code: "missing_sign_challenge_handler",
        status: null,
        details: { paymentId, challenge },
      }
    );
  }

  // Step 3: Sign domain-bound ownership challenge (NOT a second payment).
  const signatureB64 = await signChallenge(challenge.canonical_message, challenge);
  if (typeof signatureB64 !== "string" || signatureB64.trim().length === 0) {
    throw new EncoreRecoveryError(
      "options.signChallenge() must return a non-empty base64 Ed25519 signature string",
      {
        code: "invalid_challenge_signature",
      }
    );
  }

  // Step 4: Claim exact decrypted payload (never follow redirects with Ed25519 claim signature).
  const claimResp = await callFetch(fetchImpl, `${origin}/api/recovery/claim`, {
    method: "POST",
    redirect: "error",
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json",
    },
    body: JSON.stringify({
      payment_id: paymentId,
      challenge_nonce: challenge.challenge_nonce,
      signature_b64: signatureB64.trim(),
    }),
  });

  const claimBody = await readResponseBody(claimResp);

  if (claimResp.status === 410) {
    const purgedResult = {
      status: 410,
      paymentId,
      recovered: false,
      purged: true,
      data: null,
      rawText: null,
      payloadSha256: claimBody.json?.payload_sha256 ?? receipt?.payload_sha256 ?? null,
      settledTxHash: claimBody.json?.settled_tx_hash ?? receipt?.settled_tx_hash ?? null,
      settledLedger: claimBody.json?.settled_ledger ?? receipt?.settled_ledger ?? null,
      payloadExpiresAt: claimBody.json?.payload_expires_at ?? receipt?.payload_expires_at ?? null,
      message:
        claimBody.json?.message ||
        "Encrypted payload was purged after the retention window; settlement proof remains valid.",
      digestVerified: false,
      receipt,
    };
    emit("recovery_purged", purgedResult);
    return purgedResult;
  }

  if (claimResp.status === 409) {
    throw new EncoreRecoveryError(
      claimBody.json?.message || "Recovery claim rejected with 409 Conflict (receipt unpaid)",
      {
        code: claimBody.json?.error || "recovery_conflict",
        status: 409,
        details: claimBody.json ?? claimBody.rawText,
      }
    );
  }

  if (claimResp.status !== 200 || !claimBody.json) {
    throw new EncoreRecoveryError(
      claimBody.json?.message || `Recovery claim failed with HTTP ${claimResp.status}`,
      {
        code: claimBody.json?.error || "recovery_claim_failed",
        status: claimResp.status,
        details: claimBody.json ?? claimBody.rawText,
      }
    );
  }

  const claimed = claimBody.json;
  const rawPayloadText =
    typeof claimed.payload_raw === "string"
      ? claimed.payload_raw
      : typeof claimed.payload === "string"
        ? claimed.payload
        : JSON.stringify(claimed.payload);

  const receiptDigest =
    typeof receipt?.payload_sha256 === "string" ? receipt.payload_sha256.trim().toLowerCase() : "";
  const claimedDigest =
    typeof claimed.payload_sha256 === "string" ? claimed.payload_sha256.trim().toLowerCase() : "";

  if (initialPinnedDigest && receiptDigest && initialPinnedDigest !== receiptDigest) {
    throw new EncoreRecoveryError(
      `Receipt payload_sha256 diverged from initial 202 commitment for payment ${paymentId}`,
      {
        code: "digest_mismatch",
        status: 200,
        details: { paymentId, initial: initialPinnedDigest, receipt: receiptDigest },
      }
    );
  }

  const pinnedDigest = receiptDigest || initialPinnedDigest || "";
  if (!pinnedDigest) {
    throw new EncoreRecoveryError("Receipt missing pinned payload_sha256 digest", {
      code: "missing_payload_digest",
      status: 200,
      details: { receipt, claimed },
    });
  }

  if (claimedDigest && claimedDigest !== pinnedDigest) {
    throw new EncoreRecoveryError(
      `Claimed payload_sha256 does not match pinned receipt digest for payment ${paymentId}`,
      {
        code: "digest_mismatch",
        status: 200,
        details: { paymentId, pinned: pinnedDigest, claimed: claimedDigest },
      }
    );
  }

  const actualSha256 = await computeSha256Hex(rawPayloadText);
  if (actualSha256 !== pinnedDigest) {
    throw new EncoreRecoveryError(
      `Recovered payload SHA-256 mismatch for payment ${paymentId}`,
      {
        code: "digest_mismatch",
        status: 200,
        details: { paymentId, expected: pinnedDigest, actual: actualSha256 },
      }
    );
  }

  const receiptTxHash =
    typeof receipt?.settled_tx_hash === "string" ? receipt.settled_tx_hash.trim() : "";
  const claimedTxHash =
    typeof claimed.settled_tx_hash === "string" ? claimed.settled_tx_hash.trim() : "";
  if (receiptTxHash && claimedTxHash && receiptTxHash.toLowerCase() !== claimedTxHash.toLowerCase()) {
    throw new EncoreRecoveryError(
      `Claimed settled_tx_hash does not match reconciled receipt tx hash for payment ${paymentId}`,
      {
        code: "settled_tx_mismatch",
        status: 200,
        details: { paymentId, receiptTxHash, claimedTxHash },
      }
    );
  }

  const recoveredResult = {
    status: 200,
    paymentId,
    recovered: true,
    purged: false,
    data: claimed.payload,
    rawText: rawPayloadText,
    payloadSha256: pinnedDigest,
    settledTxHash: claimedTxHash || receiptTxHash || null,
    settledLedger: claimed.settled_ledger ?? receipt?.settled_ledger ?? null,
    computeCount: claimed.compute_count ?? receipt?.compute_count ?? null,
    recoveryCount: claimed.recovery_count ?? receipt?.recovery_count ?? null,
    digestVerified: true,
    receipt,
  };

  emit("recovery_claimed", {
    settledTxHash: recoveredResult.settledTxHash,
    settledLedger: recoveredResult.settledLedger,
    digestVerified: true,
  });

  return recoveredResult;
}

/**
 * Convenience wrapper: paid `POST /api/jobs` (settle-before-compute) with body-bound
 * idempotency. The JSON body is serialized once; the exact same bytes are replayed on
 * retries so the server-side `encore402.request.v2` fingerprint (SHA-256 over the exact
 * body bytes) matches and replays return the stored response with `compute_count: 1`.
 *
 * @param {string | URL} url
 * @param {{
 *   json?: unknown,
 *   body?: BodyInit | string,
 *   paymentId?: string,
 *   idempotencyKey?: string,
 *   pay?: (requirements: any, context: { paymentId: string }) => Promise<string> | string,
 *   signChallenge?: (canonicalMessage: string, challenge: any) => Promise<string> | string,
 *   fetchImpl?: typeof fetch,
 *   headers?: HeadersInit,
 *   pollIntervalMs?: number,
 *   pollTimeoutMs?: number,
 *   baseUrl?: string,
 *   onEvent?: (event: Record<string, any>) => void,
 * }} [options]
 * @returns {Promise<{ status: 200, paymentId: string, recovered: boolean, data: any, rawText: string, digestVerified: boolean, receipt: any | null }>}
 */
export async function encorePaidPost(url, options = {}) {
  return encoreFetch(url, { ...options, method: "POST" });
}

/**
 * Programmatic tenant, receipt, A2A Agent Card, and MCP JSON-RPC 2.0 client for Encore402.
 */
export class EncoreTenantClient {
  /**
   * @param {{ baseUrl?: string, apiKey?: string, fetchImpl?: typeof fetch }} [options]
   */
  constructor({ baseUrl = DEFAULT_BASE_URL, apiKey, fetchImpl = globalThis.fetch } = {}) {
    if (typeof fetchImpl !== "function") {
      throw new EncoreRecoveryError("No fetch implementation available (pass options.fetchImpl)", {
        code: "missing_fetch",
      });
    }
    const rawBase =
      typeof baseUrl === "string" && baseUrl.trim().length > 0 ? baseUrl.trim() : DEFAULT_BASE_URL;
    this.baseUrl = rawBase.replace(/\/+$/, "");
    this.apiKey = typeof apiKey === "string" && apiKey.trim().length > 0 ? apiKey.trim() : null;
    if (this.apiKey) {
      assertSecureCredentialUrl(this.baseUrl, "EncoreTenantClient API key authentication");
    }
    this.fetchImpl = fetchImpl;
    this._rpcId = 0;
  }

  /**
   * @param {Record<string, string>} [extra]
   * @returns {Record<string, string>}
   */
  _buildHeaders(extra = {}) {
    const overrides = { Accept: "application/json" };
    if (this.apiKey) {
      overrides.Authorization = `Bearer ${this.apiKey}`;
    }
    return mergeHeaders(normalizeHeaders(extra), overrides);
  }

  /**
   * @param {string} path
   * @param {{ method?: string, body?: unknown, headers?: Record<string, string> }} [options]
   * @returns {Promise<any>}
   */
  async _request(path, { method = "GET", body, headers = {} } = {}) {
    let reqHeaders = this._buildHeaders(headers);
    const init = {
      method,
      headers: reqHeaders,
    };
    if (this.apiKey) {
      init.redirect = "manual";
    }
    if (body !== undefined) {
      reqHeaders = mergeHeaders(reqHeaders, { "Content-Type": "application/json" });
      init.headers = reqHeaders;
      init.body = JSON.stringify(body);
    }

    const resp = await callFetch(this.fetchImpl, `${this.baseUrl}${path}`, init);
    if (this.apiKey && isRedirectResponse(resp)) {
      throw new EncoreRecoveryError(
        `Authenticated request to ${path} received unexpected HTTP ${resp.status} redirect`,
        {
          code: "unexpected_redirect",
          status: resp.status,
          details: { location: resp.headers?.get("location") || null },
        }
      );
    }

    const { json, rawText } = await readResponseBody(resp);

    if (!resp.ok) {
      throw new EncoreRecoveryError(
        json?.message || json?.error || `HTTP ${resp.status} for ${method} ${path}`,
        {
          code: json?.error || "http_error",
          status: resp.status,
          details: json ?? rawText,
        }
      );
    }

    return json !== null ? json : rawText;
  }

  /**
   * Returns the authenticated tenant profile and workspace statistics (`GET /api/auth/me`).
   */
  async me() {
    return this._request("/api/auth/me");
  }

  /**
   * Lists receipts scoped strictly to the authenticated tenant (`GET /api/tenant/receipts`).
   */
  async listReceipts() {
    return this._request("/api/tenant/receipts");
  }

  /**
   * Updates tenant workspace settings (`PATCH /api/tenant/settings`).
   * @param {{ display_name?: string, seller_pay_to?: string, payload_retention_seconds?: number }} patch
   */
  async updateSettings(patch) {
    return this._request("/api/tenant/settings", {
      method: "PATCH",
      body: patch,
    });
  }

  /**
   * Reads public receipt metadata by payment ID (`GET /api/receipts/{paymentId}`).
   * @param {string} paymentId
   */
  async getReceipt(paymentId) {
    return this._request(`/api/receipts/${encodeURIComponent(paymentId)}`);
  }

  /**
   * Fetches the Google A2A discovery Agent Card (`GET /.well-known/agent.json`).
   */
  async getAgentCard() {
    return this._request("/.well-known/agent.json");
  }

  /**
   * Sends a JSON-RPC 2.0 request to `POST /mcp`, including `Authorization: Bearer <apiKey>` when configured.
   * @param {string} method
   * @param {Record<string, unknown>} [params]
   */
  async _mcpRpc(method, params = {}) {
    this._rpcId += 1;
    const id = this._rpcId;
    const payload = {
      jsonrpc: "2.0",
      id,
      method,
      params,
    };

    const rpc = await this._request("/mcp", {
      method: "POST",
      body: payload,
    });

    if (!rpc || typeof rpc !== "object" || rpc.jsonrpc !== "2.0" || rpc.id !== id) {
      throw new EncoreRecoveryError(`Invalid MCP JSON-RPC 2.0 response envelope for ${method}`, {
        code: "invalid_mcp_response",
        details: rpc,
      });
    }

    if (rpc.error) {
      throw new EncoreRecoveryError(rpc.error.message || `MCP JSON-RPC error (${method})`, {
        code: "mcp_rpc_error",
        status: typeof rpc.error.code === "number" ? rpc.error.code : null,
        details: rpc.error,
      });
    }

    if (!("result" in rpc)) {
      throw new EncoreRecoveryError(`MCP JSON-RPC response missing result field for ${method}`, {
        code: "invalid_mcp_response",
        details: rpc,
      });
    }

    return rpc.result;
  }

  /**
   * Lists available MCP tools (`POST /mcp` -> `tools/list`).
   */
  async mcpListTools() {
    return this._mcpRpc("tools/list", {});
  }

  /**
   * Invokes an MCP tool by name (`POST /mcp` -> `tools/call`).
   * @param {string} name
   * @param {Record<string, unknown>} [args]
   */
  async mcpCall(name, args = {}) {
    return this._mcpRpc("tools/call", {
      name,
      arguments: args,
    });
  }

  /**
   * Executes a live 0.01 USDC Stellar Testnet drop-recovery and 409 twin control via MCP (`encore_run_testnet_recovery`).
   * Requires `apiKey` to be configured on the client.
   * Explicitly provided options (including invalid empty strings) are forwarded so the server can reject them;
   * omitted options use server defaults (`/api/fee-stats`, `drop_reply`).
   * @param {{ endpoint?: "/api/fee-stats" | "/api/ledger-head", mode?: "drop_reply" | "normal" }} [options]
   */
  async runTestnetRecoveryViaMcp(options = {}) {
    const args = {};
    if (options.endpoint !== undefined) args.endpoint = options.endpoint;
    if (options.mode !== undefined) args.mode = options.mode;
    return this.mcpCall("encore_run_testnet_recovery", args);
  }

  /**
   * Executes a live Ed25519 recovery claim via MCP (`encore_recover_payment`).
   * `/mcp` responds HTTP 200 with `isError: false` for both valid outcomes; inspect
   * `structuredContent.http_status` (`200` or `409`) and `structuredContent.verdict`
   * (`"recovered_200"` on paid Order A vs `"blocked_409"` on unpaid Twin Order B).
   * @param {string} paymentId
   */
  async recoverPaymentViaMcp(paymentId) {
    if (!paymentId || typeof paymentId !== "string") {
      throw new TypeError("paymentId must be a non-empty string");
    }
    return this.mcpCall("encore_recover_payment", { payment_id: paymentId });
  }

  /**
   * Sends a Google A2A JSON-RPC 2.0 task (`POST /a2a` -> `tasks/send`).
   * Supports `action: "x402_offer" | "run_testnet_recovery" | "recover_payment"`.
   * Explicitly supplied options (even empty strings) are forwarded so server validation rejects invalid input.
   * @param {{ action?: string, endpoint?: string, mode?: string, paymentId?: string }} [options]
   */
  async sendA2ATask(options = {}) {
    this._rpcId += 1;
    const reqId = this._rpcId;
    const params = {};
    if (options.action !== undefined) params.action = options.action;
    if (options.endpoint !== undefined) params.endpoint = options.endpoint;
    if (options.mode !== undefined) params.mode = options.mode;
    if (options.paymentId !== undefined) params.payment_id = options.paymentId;

    const rpc = await this._request("/a2a", {
      method: "POST",
      body: {
        jsonrpc: "2.0",
        id: reqId,
        method: "tasks/send",
        params,
      },
    });

    if (!rpc || typeof rpc !== "object" || rpc.jsonrpc !== "2.0" || rpc.id !== reqId) {
      throw new EncoreRecoveryError("A2A endpoint returned an invalid JSON-RPC 2.0 envelope", {
        code: "invalid_a2a_response",
        details: rpc,
      });
    }

    if (rpc.error) {
      throw new EncoreRecoveryError(rpc.error.message || "A2A JSON-RPC error (tasks/send)", {
        code: "a2a_rpc_error",
        status: typeof rpc.error.code === "number" ? rpc.error.code : null,
        details: rpc.error,
      });
    }

    if (
      !rpc.result ||
      typeof rpc.result !== "object" ||
      typeof rpc.result.id !== "string" ||
      !rpc.result.status ||
      typeof rpc.result.status !== "object" ||
      typeof rpc.result.status.state !== "string"
    ) {
      throw new EncoreRecoveryError(
        "A2A JSON-RPC response missing valid task id or status.state for tasks/send",
        {
          code: "invalid_a2a_response",
          details: rpc,
        }
      );
    }

    return rpc.result;
  }
}
