export declare const ENCORE402_SDK_VERSION: "0.1.0";

export interface EncoreRecoveryErrorOptions {
  code?: string;
  status?: number | null;
  details?: unknown;
}

export declare class EncoreRecoveryError extends Error {
  readonly code: string;
  readonly status: number | null;
  readonly details: unknown;

  constructor(message: string, options?: EncoreRecoveryErrorOptions);
}

export interface PaymentRequirementsExtra {
  areFeesSponsored?: boolean;
  [key: string]: unknown;
}

export interface PaymentRequirements {
  scheme: string;
  network: string;
  amount: string;
  asset: string;
  payTo: string;
  maxTimeoutSeconds: number;
  extra?: PaymentRequirementsExtra;
  [key: string]: unknown;
}

export interface ResourceInfo {
  url: string;
  description: string;
  mimeType: string;
}

export interface PaymentRequiredResponse {
  x402Version: number;
  error?: string;
  resource: ResourceInfo;
  accepts: PaymentRequirements[];
}

export interface PublicReceipt {
  payment_id: string;
  status: "pending_settle" | "unknown_do_not_repay" | "paid" | "escalated" | "expired" | string;
  payer: string;
  recipient: string;
  network: string;
  asset_contract: string;
  amount_stroops: number;
  auth_nonce: number;
  signature_expiration_ledger: number;
  start_ledger: number;
  payload_sha256: string;
  settled_tx_hash: string | null;
  settled_ledger: number | null;
  settled_op_index: number | null;
  compute_count: number;
  recovery_count: number;
  last_error: string | null;
  payload_available: boolean;
  created_at: string;
  updated_at: string;
  payload_expires_at: string;
}

export interface RecoveryChallenge {
  challenge_nonce: string;
  payment_id: string;
  payer_address: string;
  domain: string;
  expires_at_unix: number;
  canonical_message: string;
}

export interface EncoreFetchEvent {
  type:
    | "request_start"
    | "direct_ok"
    | "payment_required"
    | "payment_submitted"
    | "paid_ok"
    | "transport_drop"
    | "recovery_triggered"
    | "recovery_loop_start"
    | "receipt_poll_retry"
    | "receipt_polled"
    | "challenge_received"
    | "recovery_purged"
    | "recovery_claimed";
  paymentId: string;
  [key: string]: unknown;
}

export interface EncoreFetchOptions {
  /** HTTP method of the paid request: `GET` (compute-before-settle) or `POST` (settle-before-compute). Defaults to `GET`. */
  method?: string;
  /** Raw request body for paid `POST` requests. Replayed byte-identically on retries. */
  body?: BodyInit | string;
  /** JSON request body for paid `POST` requests (serialized once; implies `Content-Type: application/json`). */
  json?: unknown;
  /** Explicit Content-Type override for the request body. */
  contentType?: string;
  /** Stable idempotent `X-Payment-Id`. Generated with `crypto.randomUUID()` when omitted. */
  paymentId?: string;
  /** Alias for `paymentId` sent as the standard `Idempotency-Key` header; must match when both are provided. */
  idempotencyKey?: string;
  /** Called at most once on HTTP 402; must return a base64 `PAYMENT-SIGNATURE` header value. */
  pay?: (
    requirements: PaymentRequiredResponse,
    context: { paymentId: string }
  ) => Promise<string> | string;
  /** Called during recovery to sign `challenge.canonical_message` with the payer's Stellar Ed25519 key. */
  signChallenge?: (
    canonicalMessage: string,
    challenge: RecoveryChallenge
  ) => Promise<string> | string;
  /** Custom Fetch API implementation (defaults to `globalThis.fetch`). */
  fetchImpl?: typeof fetch;
  /** Optional extra headers sent on the paid request. */
  headers?: HeadersInit;
  /** Receipt polling interval in milliseconds (defaults to `1500`). */
  pollIntervalMs?: number;
  /** Maximum time in milliseconds to wait for receipt reconciliation (defaults to `45000`). */
  pollTimeoutMs?: number;
  /** Optional origin override for `/api/receipts/*` and `/api/recovery/*` endpoints. */
  baseUrl?: string;
  /** Optional structured lifecycle event hook. */
  onEvent?: (event: EncoreFetchEvent) => void;
}

export interface EncoreFetchDirectResult<T = unknown> {
  status: 200;
  paymentId: string;
  recovered: false;
  data: T;
  rawText: string;
  digestVerified: boolean;
  receipt: null;
}

export interface EncoreFetchRecoveredResult<T = unknown> {
  status: 200;
  paymentId: string;
  recovered: true;
  purged: false;
  data: T;
  rawText: string;
  payloadSha256: string;
  settledTxHash: string | null;
  settledLedger: number | null;
  computeCount: number | null;
  recoveryCount: number | null;
  digestVerified: true;
  receipt: PublicReceipt;
}

export interface EncoreFetchPurgedResult {
  status: 410;
  paymentId: string;
  recovered: false;
  purged: true;
  data: null;
  rawText: null;
  payloadSha256: string | null;
  settledTxHash: string | null;
  settledLedger: number | null;
  payloadExpiresAt: string | null;
  message: string;
  digestVerified: false;
  receipt: PublicReceipt;
}

export type EncoreFetchResult<T = unknown> =
  | EncoreFetchDirectResult<T>
  | EncoreFetchRecoveredResult<T>
  | EncoreFetchPurgedResult;

export declare function computeSha256Hex(
  input: string | Uint8Array | ArrayBuffer | ArrayBufferView
): Promise<string>;

export declare function encoreFetch<T = unknown>(
  url: string | URL,
  options?: EncoreFetchOptions
): Promise<EncoreFetchResult<T>>;

/** Paid `POST /api/jobs` helper (settle-before-compute) with body-bound idempotency. */
export declare function encorePaidPost<T = unknown>(
  url: string | URL,
  options?: EncoreFetchOptions
): Promise<EncoreFetchResult<T>>;

export interface EncoreTenantClientOptions {
  baseUrl?: string;
  apiKey?: string;
  fetchImpl?: typeof fetch;
}

export interface TenantProfile {
  tenant_id: string;
  wallet_address: string;
  wallet_provider: string;
  is_demo_user: boolean;
  max_active_api_keys: number;
  display_name: string;
  seller_pay_to: string;
  payload_retention_seconds: number;
  created_at: string;
}

export interface TenantMeResponse {
  authenticated: boolean;
  auth_method?: string;
  tenant: TenantProfile | null;
  stats?: {
    total_receipts: number;
    paid_receipts: number;
    locked_receipts: number;
    active_api_keys: number;
  };
}

export interface TenantReceiptsResponse {
  tenant_id: string;
  receipts: PublicReceipt[];
}

export interface TenantSettingsPatch {
  display_name?: string;
  seller_pay_to?: string;
  payload_retention_seconds?: number;
}

export interface TenantSettingsResponse {
  tenant: TenantProfile;
}

export interface AgentCard {
  name: string;
  description?: string;
  url: string;
  version?: string;
  capabilities?: Record<string, unknown>;
  skills?: Array<Record<string, unknown>>;
  [key: string]: unknown;
}

export interface McpToolDefinition {
  name: string;
  description?: string;
  inputSchema?: Record<string, unknown>;
}

export interface McpToolsListResult {
  tools: McpToolDefinition[];
}

export interface McpToolCallResult {
  content?: Array<{ type: string; text?: string; [key: string]: unknown }>;
  structuredContent?: unknown;
  isError?: boolean;
  [key: string]: unknown;
}

export interface A2ATaskOptions {
  action?: "x402_offer" | "run_testnet_recovery" | "recover_payment";
  endpoint?: "/api/fee-stats" | "/api/ledger-head";
  mode?: "drop_reply" | "normal";
  paymentId?: string;
}

export interface A2ATaskResult {
  id: string;
  status: { state: string; [key: string]: unknown };
  artifacts?: Array<{
    name?: string;
    parts?: Array<{ kind: string; data?: unknown; text?: string }>;
  }>;
  metadata?: Record<string, unknown>;
}

export declare class EncoreTenantClient {
  readonly baseUrl: string;
  readonly apiKey: string | null;
  readonly fetchImpl: typeof fetch;

  constructor(options?: EncoreTenantClientOptions);

  me(): Promise<TenantMeResponse>;
  listReceipts(): Promise<TenantReceiptsResponse>;
  updateSettings(patch: TenantSettingsPatch): Promise<TenantSettingsResponse>;
  getReceipt(paymentId: string): Promise<PublicReceipt>;
  getAgentCard(): Promise<AgentCard>;
  mcpListTools(): Promise<McpToolsListResult>;
  mcpCall(name: string, args?: Record<string, unknown>): Promise<McpToolCallResult>;
  runTestnetRecoveryViaMcp(options?: {
    endpoint?: "/api/fee-stats" | "/api/ledger-head";
    mode?: "drop_reply" | "normal";
  }): Promise<McpToolCallResult>;
  recoverPaymentViaMcp(paymentId: string): Promise<McpToolCallResult>;
  sendA2ATask(options?: A2ATaskOptions): Promise<A2ATaskResult>;
}
