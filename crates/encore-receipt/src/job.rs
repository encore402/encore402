use serde_json::{Value, json};

use crate::crypto::{compute_request_fingerprint_v2, compute_sha256_hex};

pub const JOB_ID_DOMAIN: &str = "encore402.job.id.v1";
pub const JOB_RESULT_DOMAIN: &str = "encore402.job.result.v1";
pub const JOB_SUMMARY_PREVIEW_CHARS: usize = 256;
pub const JOB_COMPUTE_UNIT_BYTES: usize = 4096;

pub fn job_compute_units(body_len: usize) -> u64 {
    1 + (body_len as u64 / JOB_COMPUTE_UNIT_BYTES as u64)
}

pub fn compute_job_id(payment_id: &str, request_fingerprint: &str) -> String {
    let digest = compute_sha256_hex(
        format!("{JOB_ID_DOMAIN}\n{payment_id}\n{request_fingerprint}").as_bytes(),
    );
    format!("job_{digest}")
}

fn truncate_preview(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

fn summarize_input(parsed: &Value) -> Value {
    let top_level_type = match parsed {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };

    let mut keys: Vec<String> = parsed
        .as_object()
        .map(|obj| obj.keys().take(16).cloned().collect())
        .unwrap_or_default();
    keys.sort();
    let key_count = parsed.as_object().map(|obj| obj.len()).unwrap_or(0);
    let array_length = parsed.as_array().map(|arr| arr.len()).unwrap_or(0);
    let string_length = parsed.as_str().map(|s| s.chars().count()).unwrap_or(0);
    let compact = serde_json::to_string(parsed).unwrap_or_default();

    json!({
        "top_level_type": top_level_type,
        "key_count": key_count,
        "keys": keys,
        "array_length": array_length,
        "string_length": string_length,
        "preview": truncate_preview(&compact, JOB_SUMMARY_PREVIEW_CHARS),
    })
}

pub fn compute_job_result_bytes(
    payment_id: &str,
    request_fingerprint: &str,
    request_body: &[u8],
) -> Result<Vec<u8>, String> {
    let parsed: Value = serde_json::from_slice(request_body)
        .map_err(|err| format!("job request body is not valid JSON: {err}"))?;
    let input_sha256 = compute_sha256_hex(request_body);
    let job_id = compute_job_id(payment_id, request_fingerprint);
    let compute_units = job_compute_units(request_body.len());
    let result_digest = compute_sha256_hex(
        format!("{JOB_RESULT_DOMAIN}\n{job_id}\n{input_sha256}\n{compute_units}").as_bytes(),
    );
    let result = json!({
        "job_id": job_id,
        "status": "completed",
        "execution_mode": "settle_before_compute",
        "idempotency_profile": "stellar-x402-idempotency-v1",
        "payment_id": payment_id,
        "request_fingerprint": request_fingerprint,
        "input_sha256": input_sha256,
        "input_bytes": request_body.len(),
        "input_summary": summarize_input(&parsed),
        "compute_units": compute_units,
        "compute_count": 1,
        "result": {
            "algorithm": "sha256",
            "digest": result_digest,
        },
    });
    serde_json::to_vec(&result).map_err(|err| format!("failed to serialize job result: {err}"))
}

pub fn compute_request_fingerprint_v2_for_job(
    method: &str,
    path: &str,
    query: Option<&str>,
    content_type: Option<&str>,
    body: &[u8],
) -> String {
    compute_request_fingerprint_v2(method, path, query, content_type, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_compute_units_derives_from_bounded_body_size() {
        assert_eq!(job_compute_units(0), 1);
        assert_eq!(job_compute_units(1), 1);
        assert_eq!(job_compute_units(4095), 1);
        assert_eq!(job_compute_units(4096), 2);
        assert_eq!(job_compute_units(8192), 3);
        assert_eq!(job_compute_units(131_072), 33);
        assert!(job_compute_units(131_072) <= 64);
    }

    #[test]
    fn job_result_is_deterministic_and_reports_compute_count_one() {
        let body = br#"{"input":"hello","limit":3}"#;
        let fp = "ab".repeat(32);
        let first = compute_job_result_bytes("pay-1", &fp, body).expect("job result");
        let second = compute_job_result_bytes("pay-1", &fp, body).expect("job result");
        assert_eq!(first, second);

        let value: Value = serde_json::from_slice(&first).expect("json result");
        assert_eq!(value["compute_count"], 1);
        assert_eq!(value["status"], "completed");
        assert_eq!(value["execution_mode"], "settle_before_compute");
        assert_eq!(value["idempotency_profile"], "stellar-x402-idempotency-v1");
        assert_eq!(value["job_id"], compute_job_id("pay-1", &fp));
        assert_eq!(value["input_sha256"], compute_sha256_hex(body));
        assert_eq!(value["input_bytes"], body.len());

        let different_body =
            compute_job_result_bytes("pay-1", &fp, br#"{"input":"hello","limit":4}"#)
                .expect("job result");
        assert_ne!(first, different_body);

        let different_key = compute_job_result_bytes("pay-2", &fp, body).expect("job result");
        assert_ne!(first, different_key);
    }

    #[test]
    fn job_result_rejects_non_json_body() {
        let err = compute_job_result_bytes("pay-1", &"ab".repeat(32), b"not json")
            .expect_err("invalid json must fail");
        assert!(err.contains("not valid JSON"));
    }
}
