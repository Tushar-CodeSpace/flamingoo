//! Strict YAML parser implementing `PipelineParser`.

use std::collections::BTreeSet;
use std::str::FromStr;

use sha2::{Digest, Sha256};

use crate::error::CoreError;
use crate::pipeline::expr::{evaluate_expression, ExprContext, ExprStatus};
use crate::pipeline::schema::{ExecutorKind, PipelineSpec, MAX_YAML_BYTES};

#[derive(Debug, Clone)]
pub struct ParsedPipeline {
    pub spec: PipelineSpec,
    pub canonical_json: String,
    pub content_hash: String,
    pub warnings: Vec<String>,
}

pub trait PipelineParser: Send + Sync {
    /// Parses and validates raw YAML text (enforces 256 KiB cap, unknown field rejection,
    /// identifier format, unique step IDs, executor/image consistency, and cron syntax).
    fn parse(&self, yaml_src: &str) -> Result<ParsedPipeline, CoreError>;
}

#[derive(Debug, Default, Clone)]
pub struct SerdeYamlParser;

impl PipelineParser for SerdeYamlParser {
    fn parse(&self, yaml_src: &str) -> Result<ParsedPipeline, CoreError> {
        if yaml_src.len() > MAX_YAML_BYTES {
            return Err(CoreError::validation(format!(
                "pipeline YAML exceeds {MAX_YAML_BYTES} byte limit (got {} bytes)",
                yaml_src.len()
            )));
        }

        let spec: PipelineSpec = serde_yaml_ng::from_str(yaml_src)
            .map_err(|err| CoreError::validation(format!("invalid pipeline YAML: {err}")))?;

        let mut warnings = Vec::new();
        validate_spec(&spec, &mut warnings)?;

        let canonical_json = serde_json::to_string(&spec)?;
        let digest = Sha256::digest(canonical_json.as_bytes());
        let content_hash = hex::encode(digest);

        Ok(ParsedPipeline {
            spec,
            canonical_json,
            content_hash,
            warnings,
        })
    }
}

/// Normalizes 5-field cron (`m h dom mon dow`) to 6-field (`0 m h dom mon dow`)
/// expected by the `cron` crate.
pub fn normalize_cron_expr(expr: &str) -> Result<String, CoreError> {
    let trimmed = expr.trim();
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    let normalized = match fields.len() {
        5 => format!("0 {trimmed}"),
        6 | 7 => trimmed.to_string(),
        n => {
            return Err(CoreError::validation(format!(
                "cron expression must have 5, 6, or 7 fields (got {n}): '{trimmed}'"
            )));
        }
    };
    cron::Schedule::from_str(&normalized).map_err(|err| {
        CoreError::validation(format!("invalid cron expression '{trimmed}': {err}"))
    })?;
    Ok(normalized)
}

fn is_valid_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

fn is_safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') {
        return false;
    }
    !path.split('/').any(|seg| seg == "..")
}

fn validate_spec(spec: &PipelineSpec, warnings: &mut Vec<String>) -> Result<(), CoreError> {
    if spec.schema_version != 1 {
        return Err(CoreError::validation_field(
            "schema_version",
            format!(
                "unsupported schema_version {} (expected 1)",
                spec.schema_version
            ),
        ));
    }
    let name_len = spec.name.trim().len();
    if name_len == 0 || name_len > 120 {
        return Err(CoreError::validation_field(
            "name",
            "pipeline name must be between 1 and 120 characters",
        ));
    }

    let has_manual = spec.on.manual.is_some();
    let has_schedule = !spec.on.schedule.is_empty();
    let has_webhook = spec.on.webhook.is_some();
    if !has_manual && !has_schedule && !has_webhook {
        return Err(CoreError::validation_field(
            "on",
            "at least one trigger mode (manual, schedule, or webhook) must be defined",
        ));
    }

    for (idx, sched) in spec.on.schedule.iter().enumerate() {
        normalize_cron_expr(&sched.cron).map_err(|err| {
            CoreError::validation_field(format!("on.schedule[{idx}].cron"), err.to_string())
        })?;
    }

    if let Some(conc) = &spec.concurrency {
        if conc.group.trim().is_empty() {
            return Err(CoreError::validation_field(
                "concurrency.group",
                "concurrency group cannot be empty",
            ));
        }
        if conc.max_parallel == 0 {
            return Err(CoreError::validation_field(
                "concurrency.max_parallel",
                "max_parallel must be >= 1",
            ));
        }
    }

    if spec.jobs.is_empty() {
        return Err(CoreError::validation_field(
            "jobs",
            "pipeline must define at least one job",
        ));
    }

    let dummy_ctx = ExprContext {
        status: ExprStatus::Success,
        env: spec.env.clone(),
        inputs: Default::default(),
        steps: Default::default(),
        needs: Default::default(),
        trigger_type: "manual".to_string(),
        trigger_ref_name: "main".to_string(),
    };

    for (job_id, job) in &spec.jobs {
        if !is_valid_ident(job_id) {
            return Err(CoreError::validation_field(
                format!("jobs.{job_id}"),
                "job id must match ^[a-zA-Z][a-zA-Z0-9_-]{0,63}$",
            ));
        }
        if job.timeout_seconds == 0 {
            return Err(CoreError::validation_field(
                format!("jobs.{job_id}.timeout_seconds"),
                "timeout_seconds must be >= 1",
            ));
        }

        let has_docker_label = job.runs_on.iter().any(|l| l == "docker");
        match (job.executor, job.image.as_deref(), has_docker_label) {
            (Some(ExecutorKind::Shell), Some(_), _) => {
                return Err(CoreError::validation_field(
                    format!("jobs.{job_id}.image"),
                    "cannot specify 'image' when executor is 'shell'",
                ));
            }
            (Some(ExecutorKind::Docker), None, _) | (None, None, true) => {
                return Err(CoreError::validation_field(
                    format!("jobs.{job_id}.image"),
                    "docker executor or 'docker' label requires an 'image'",
                ));
            }
            _ => {}
        }

        if let Some(wd) = &job.working_dir {
            if !is_safe_relative_path(wd) {
                return Err(CoreError::validation_field(
                    format!("jobs.{job_id}.working_dir"),
                    "working_dir must be a relative path without '..'",
                ));
            }
        }

        if let Some(cond) = &job.condition {
            evaluate_expression(cond, &dummy_ctx).map_err(|err| {
                CoreError::validation_field(format!("jobs.{job_id}.if"), err.to_string())
            })?;
        }

        if let Some(artifacts) = &job.artifacts {
            for dl in &artifacts.download {
                if !is_safe_relative_path(&dl.path) {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.artifacts.download"),
                        format!("download path '{}' must be relative without '..'", dl.path),
                    ));
                }
                if !job.needs.contains(&dl.from_job) {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.artifacts.download"),
                        format!(
                            "artifact '{}' references '{}' which is not in jobs.{job_id}.needs",
                            dl.name, dl.from_job
                        ),
                    ));
                }
            }
            for ul in &artifacts.upload {
                if ul.name.trim().is_empty() || ul.paths.is_empty() {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.artifacts.upload"),
                        "artifact upload requires non-empty name and paths",
                    ));
                }
                if ul.retention_days == 0 {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.artifacts.upload"),
                        "retention_days must be >= 1",
                    ));
                }
            }
        }

        if job.steps.is_empty() {
            return Err(CoreError::validation_field(
                format!("jobs.{job_id}.steps"),
                "job must define at least one step",
            ));
        }

        let mut step_ids = BTreeSet::new();
        for (idx, step) in job.steps.iter().enumerate() {
            if !is_valid_ident(&step.id) {
                return Err(CoreError::validation_field(
                    format!("jobs.{job_id}.steps[{idx}].id"),
                    format!("invalid step id '{}'", step.id),
                ));
            }
            if !step_ids.insert(step.id.as_str()) {
                return Err(CoreError::validation_field(
                    format!("jobs.{job_id}.steps[{idx}].id"),
                    format!("duplicate step id '{}'", step.id),
                ));
            }
            if step.name.trim().is_empty() {
                return Err(CoreError::validation_field(
                    format!("jobs.{job_id}.steps[{idx}].name"),
                    "step name cannot be empty",
                ));
            }
            match (step.run.as_deref(), step.uses.as_deref()) {
                (Some(script), None) => {
                    if script.trim().is_empty() {
                        return Err(CoreError::validation_field(
                            format!("jobs.{job_id}.steps[{idx}].run"),
                            "step run script cannot be empty",
                        ));
                    }
                    if !step.with.is_empty() {
                        return Err(CoreError::validation_field(
                            format!("jobs.{job_id}.steps[{idx}].with"),
                            "'with' inputs are only valid on steps specifying 'uses'",
                        ));
                    }
                }
                (None, Some(uses_ref)) => {
                    let parsed_ref =
                        crate::pipeline::actions::parse_action_ref(uses_ref).map_err(|err| {
                            CoreError::validation_field(
                                format!("jobs.{job_id}.steps[{idx}].uses"),
                                err.to_string(),
                            )
                        })?;
                    if crate::pipeline::actions::resolve_builtin_shim(&parsed_ref, &step.with)
                        .is_none()
                    {
                        warnings.push(format!(
                            "step '{}.{}.{}' references '{}' which requires a local composite action.yml",
                            spec.name, job_id, step.id, uses_ref
                        ));
                    }
                }
                (Some(_), Some(_)) => {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.steps[{idx}]"),
                        "step cannot define both 'run' and 'uses'",
                    ));
                }
                (None, None) => {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.steps[{idx}]"),
                        "step must define either 'run' or 'uses'",
                    ));
                }
            }
            if let Some(wd) = &step.working_dir {
                if !is_safe_relative_path(wd) {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.steps[{idx}].working_dir"),
                        "step working_dir must be a relative path without '..'",
                    ));
                }
            }
            if let Some(cond) = &step.condition {
                evaluate_expression(cond, &dummy_ctx).map_err(|err| {
                    CoreError::validation_field(
                        format!("jobs.{job_id}.steps[{idx}].if"),
                        err.to_string(),
                    )
                })?;
            }
        }

        if job.effective_executor() == ExecutorKind::Shell && job.secrets.is_empty() {
            let _ = &warnings;
        }
    }

    if spec.jobs.len() > 64 {
        warnings.push(format!(
            "pipeline defines {} jobs (v1 ceiling is 128)",
            spec.jobs.len()
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_YAML: &str = r#"
schema_version: 1
name: sample-ci
on:
  manual:
    enabled: true
  schedule:
    - cron: "0 3 * * 1-5"
      ref_name: main
jobs:
  test:
    runs_on: [self-hosted, linux, shell]
    steps:
      - id: run_tests
        name: Run tests
        run: echo ok
  package:
    needs: [test]
    image: rust:1.82-bookworm
    steps:
      - id: build
        name: Build
        run: echo build
"#;

    #[test]
    fn parses_valid_yaml_and_normalizes_cron() {
        let parsed = SerdeYamlParser.parse(VALID_YAML).unwrap();
        assert_eq!(parsed.spec.name, "sample-ci");
        assert_eq!(parsed.content_hash.len(), 64);
        assert_eq!(
            parsed.spec.jobs["package"].effective_executor(),
            ExecutorKind::Docker
        );
        assert_eq!(
            parsed.spec.jobs["package"].effective_runs_on(),
            vec!["self-hosted", "linux", "docker"]
        );
        assert_eq!(normalize_cron_expr("0 3 * * 1-5").unwrap(), "0 0 3 * * 1-5");
    }

    #[test]
    fn rejects_unknown_fields() {
        let bad = "schema_version: 1\nname: bad\nunknown_key: true\non:\n  manual:\n    enabled: true\njobs:\n  a:\n    steps:\n      - id: s1\n        name: S1\n        run: echo hi\n";
        assert!(SerdeYamlParser.parse(bad).is_err());
    }

    #[test]
    fn rejects_shell_with_image_and_docker_without_image() {
        let bad_shell = "schema_version: 1\nname: bad\non:\n  manual:\n    enabled: true\njobs:\n  a:\n    executor: shell\n    image: alpine:latest\n    steps:\n      - id: s1\n        name: S1\n        run: echo hi\n";
        assert!(SerdeYamlParser.parse(bad_shell).is_err());

        let bad_docker = "schema_version: 1\nname: bad\non:\n  manual:\n    enabled: true\njobs:\n  a:\n    runs_on: [self-hosted, linux, docker]\n    steps:\n      - id: s1\n        name: S1\n        run: echo hi\n";
        assert!(SerdeYamlParser.parse(bad_docker).is_err());
    }

    #[test]
    fn accepts_uses_action_modules_and_rejects_both_run_and_uses() {
        let valid_uses = r#"
schema_version: 1
name: uses-test
on:
  manual:
    enabled: true
jobs:
  ci:
    steps:
      - id: checkout
        name: Checkout
        uses: actions/checkout@v4
        with:
          repository: octocat/hello-world
          ref: main
      - id: local
        name: Local composite
        uses: ./.flamingoo/actions/custom
"#;
        let parsed = SerdeYamlParser.parse(valid_uses).unwrap();
        assert_eq!(
            parsed.spec.jobs["ci"].steps[0].uses.as_deref(),
            Some("actions/checkout@v4")
        );
        assert_eq!(parsed.warnings.len(), 1);

        let both = "schema_version: 1\nname: bad\non:\n  manual:\n    enabled: true\njobs:\n  a:\n    steps:\n      - id: s1\n        name: S1\n        run: echo hi\n        uses: actions/checkout@v4\n";
        assert!(SerdeYamlParser.parse(both).is_err());
    }
}
