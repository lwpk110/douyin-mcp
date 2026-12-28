use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use content_mcp_core::{CoreError, CoreResult};
use content_mcp_declarative::{
    extract_template_vars, render_http_step, DeclarativePluginManifest, HttpStepDef,
    L2ProtocolRunner, PluginHotReloader, RequestBodySpec, TemplateContext,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Result of validating a declarative plugin manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationReport {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub dry_run_requests: Vec<DryRunRequestSummary>,
    pub auth_probe_ok: Option<bool>,
}

/// Safe, redacted summary of a dry-run rendered HTTP request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DryRunRequestSummary {
    pub scope: String,
    pub step_id: String,
    pub method: String,
    pub url: String,
    pub content_type: Option<String>,
    pub redacted_headers: BTreeMap<String, String>,
    pub body_preview: Option<String>,
}

/// Static validator, secret-leak scanner, dry-run renderer, and one-click registrar
/// for declarative plugin manifests.
pub struct DeclarativeVerifier;

impl DeclarativeVerifier {
    /// Run static schema/variable checks and secret-leak detection.
    pub fn validate_static(
        manifest: &DeclarativePluginManifest,
        forbidden_secrets: &BTreeSet<String>,
    ) -> VerificationReport {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();

        if let Err(e) = manifest.validate() {
            errors.push(e.to_string());
        }

        // Check template variable references and URLs in publish action and custom tools.
        if let Some(publish) = &manifest.actions.publish {
            check_steps(
                "actions.publish",
                &publish.steps,
                None,
                &mut errors,
                &mut warnings,
            );
        }
        if let Some(status) = &manifest.actions.status {
            check_steps(
                "actions.status",
                &status.steps,
                None,
                &mut errors,
                &mut warnings,
            );
        }
        for tool in &manifest.custom_tools {
            let props = tool
                .input_schema
                .get("properties")
                .and_then(Value::as_object)
                .map(|m| m.keys().cloned().collect::<BTreeSet<_>>());
            check_steps(
                &format!("custom_tool.{}", tool.name),
                &tool.steps,
                props.as_ref(),
                &mut errors,
                &mut warnings,
            );
        }

        // Scan serialized YAML for leaked raw secrets.
        if let Ok(yaml) = manifest.to_yaml() {
            scan_for_secret_leaks(&yaml, forbidden_secrets, &mut errors);
        }

        VerificationReport {
            valid: errors.is_empty(),
            errors,
            warnings,
            dry_run_requests: Vec::new(),
            auth_probe_ok: None,
        }
    }

    /// Run static validation plus dry-run request rendering using `sample_input`.
    pub fn validate_with_dry_run(
        manifest: &DeclarativePluginManifest,
        sample_input: &Value,
        forbidden_secrets: &BTreeSet<String>,
    ) -> VerificationReport {
        let mut report = Self::validate_static(manifest, forbidden_secrets);

        let mut placeholder_headers = BTreeMap::new();
        for binding in &manifest.session_headers {
            placeholder_headers.insert(binding.name.clone(), "[SESSION_VALUE]".to_string());
        }

        let ctx = TemplateContext::from_input_value(sample_input)
            .with_session_headers(placeholder_headers);

        if let Some(publish) = &manifest.actions.publish {
            for step in &publish.steps {
                if let Ok(rendered) = render_http_step(&manifest.base_url, step, &ctx) {
                    report.dry_run_requests.push(DryRunRequestSummary {
                        scope: "actions.publish".into(),
                        step_id: rendered.step_id,
                        method: rendered.method,
                        url: rendered.url,
                        content_type: rendered.content_type,
                        redacted_headers: redact_header_map(&rendered.headers),
                        body_preview: if rendered.body_bytes.is_empty() {
                            None
                        } else {
                            Some(String::from_utf8_lossy(&rendered.body_bytes).to_string())
                        },
                    });
                }
            }
        }

        for tool in &manifest.custom_tools {
            for step in &tool.steps {
                match render_http_step(&manifest.base_url, step, &ctx) {
                    Ok(rendered) => {
                        report.dry_run_requests.push(DryRunRequestSummary {
                            scope: format!("custom_tool.{}", tool.name),
                            step_id: rendered.step_id,
                            method: rendered.method,
                            url: rendered.url,
                            content_type: rendered.content_type,
                            redacted_headers: redact_header_map(&rendered.headers),
                            body_preview: if rendered.body_bytes.is_empty() {
                                None
                            } else {
                                Some(String::from_utf8_lossy(&rendered.body_bytes).to_string())
                            },
                        });
                    }
                    Err(e) => {
                        report.warnings.push(format!(
                            "dry-run render skipped for custom_tool.{} step '{}': {e}",
                            tool.name, step.id
                        ));
                    }
                }
            }
        }

        report
    }

    /// Optional live probe against `manifest.auth_probe`.
    pub async fn probe_auth(
        manifest: &DeclarativePluginManifest,
        session_headers: BTreeMap<String, String>,
    ) -> CoreResult<bool> {
        let Some(probe) = &manifest.auth_probe else {
            return Err(CoreError::InvalidArgument(
                "manifest defines no auth_probe".into(),
            ));
        };
        let runner = L2ProtocolRunner::new();
        let ctx = TemplateContext::default().with_session_headers(session_headers);
        runner.probe_auth(&manifest.base_url, probe, &ctx).await
    }

    /// Persist a validated manifest as YAML into `reloader.dir()` and immediately hot-reload it.
    pub fn save_and_register(
        manifest: &DeclarativePluginManifest,
        reloader: &PluginHotReloader,
        forbidden_secrets: &BTreeSet<String>,
    ) -> CoreResult<PathBuf> {
        let report = Self::validate_static(manifest, forbidden_secrets);
        if !report.valid {
            return Err(CoreError::InvalidArgument(format!(
                "declarative plugin verification failed: {}",
                report.errors.join("; ")
            )));
        }
        std::fs::create_dir_all(reloader.dir()).map_err(|e| {
            CoreError::Internal(format!(
                "failed to create declarative plugin dir '{}': {e}",
                reloader.dir().display()
            ))
        })?;
        let filename = sanitize_filename(&manifest.id) + ".yaml";
        let path = reloader.dir().join(filename);
        let yaml = manifest.to_yaml()?;
        write_manifest_file(&path, &yaml)?;
        reloader.reload_now()?;
        Ok(path)
    }
}

fn check_steps(
    scope: &str,
    steps: &[HttpStepDef],
    declared_inputs: Option<&BTreeSet<String>>,
    errors: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    let mut prev_ids = BTreeSet::new();
    for step in steps {
        if step.id.trim().is_empty() {
            errors.push(format!("{scope}: step id cannot be empty"));
        }
        if step.url.trim().is_empty() {
            errors.push(format!("{scope}.{}: step url cannot be empty", step.id));
        }

        let mut vars = extract_template_vars(&step.url);
        for v in step.query.values() {
            vars.extend(extract_template_vars(v));
        }
        for v in step.headers.values() {
            vars.extend(extract_template_vars(v));
        }
        if let Some(body) = &step.body {
            collect_body_vars(body, &mut vars);
        }

        for var in vars {
            if let Some(field) = var.strip_prefix("input.") {
                let top = field.split('.').next().unwrap_or(field);
                if let Some(allowed) = declared_inputs {
                    if !allowed.contains(top) {
                        warnings.push(format!(
                            "{scope}.{}: references input '{top}' not declared in input_schema.properties",
                            step.id
                        ));
                    }
                }
            } else if let Some(rest) = var.strip_prefix("steps.") {
                let ref_step = rest.split('.').next().unwrap_or("");
                if !prev_ids.contains(ref_step) {
                    errors.push(format!(
                        "{scope}.{}: references step '{ref_step}' before it has executed",
                        step.id
                    ));
                }
            } else if !var.starts_with("session.header.") && !var.starts_with("session.cookie.") {
                warnings.push(format!(
                    "{scope}.{}: unknown template namespace '{{{{{var}}}}}'",
                    step.id
                ));
            }
        }
        prev_ids.insert(step.id.clone());
    }
}

fn collect_body_vars(body: &RequestBodySpec, out: &mut Vec<String>) {
    match body {
        RequestBodySpec::None => {}
        RequestBodySpec::Json { value } => collect_json_vars(value, out),
        RequestBodySpec::Form { fields } => {
            for v in fields.values() {
                out.extend(extract_template_vars(v));
            }
        }
        RequestBodySpec::Multipart { fields } => {
            for f in fields {
                out.extend(extract_template_vars(&f.value));
                if let Some(fname) = &f.filename {
                    out.extend(extract_template_vars(fname));
                }
            }
        }
        RequestBodySpec::Raw { body, .. } => {
            out.extend(extract_template_vars(body));
        }
    }
}

fn collect_json_vars(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.extend(extract_template_vars(s)),
        Value::Array(arr) => {
            for item in arr {
                collect_json_vars(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_json_vars(item, out);
            }
        }
        _ => {}
    }
}

fn scan_for_secret_leaks(
    yaml: &str,
    forbidden_secrets: &BTreeSet<String>,
    errors: &mut Vec<String>,
) {
    let lower = yaml.to_ascii_lowercase();
    for line in lower.lines() {
        let trimmed = line.trim();
        if trimmed.contains("bearer ") && !trimmed.contains("{{") {
            errors.push("potential leaked Bearer token in declarative manifest".into());
            break;
        }
        if trimmed.contains("sessionid=") && !trimmed.contains("{{") {
            errors.push("potential leaked sessionid cookie in declarative manifest".into());
            break;
        }
    }
    for secret in forbidden_secrets {
        if !secret.is_empty() && yaml.contains(secret.as_str()) {
            errors.push("raw captured session credential leaked into declarative manifest".into());
            break;
        }
    }
}

fn redact_header_map(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (k, v) in headers {
        let lower = k.to_ascii_lowercase();
        if crate::record::is_sensitive_header(&lower) {
            out.insert(k.clone(), "[REDACTED]".to_string());
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn sanitize_filename(id: &str) -> String {
    let s: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "plugin".to_string()
    } else {
        s
    }
}

fn write_manifest_file(path: &Path, content: &str) -> CoreResult<()> {
    std::fs::write(path, content).map_err(|e| {
        CoreError::Internal(format!(
            "failed to write declarative manifest '{}': {e}",
            path.display()
        ))
    })
}
