//! Pipeline YAML schema, strict parser, expression evaluator, and DAG planner.

pub mod actions;
pub mod dag;
pub mod expr;
pub mod parser;
pub mod schema;

pub use actions::{
    build_action_input_env, builtin_action_catalog, load_action_manifest, parse_action_ref,
    resolve_builtin_shim, ActionManifest, ActionRef, ResolvedAction,
};

pub use dag::{DagPlan, DagPlanner, DagTransitions, KahnDagPlanner};
pub use expr::{evaluate_expression, render_template, ExprContext, ExprStatus};
pub use parser::{normalize_cron_expr, ParsedPipeline, PipelineParser, SerdeYamlParser};
pub use schema::{
    ArtifactDownloadSpec, ArtifactUploadSpec, ArtifactsSpec, ConcurrencySpec, ExecutorKind,
    IfNoFilesFound, InputSpec, JobSpec, ManualTriggerSpec, PipelineSpec, ScheduleSpec, StepSpec,
    TriggerConfig, WebhookSpec,
};
