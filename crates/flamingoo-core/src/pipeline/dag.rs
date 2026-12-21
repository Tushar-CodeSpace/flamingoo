//! DAG validation, cycle detection (Kahn's algorithm), and transition evaluation.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::pipeline::expr::{evaluate_expression, ExprContext, ExprStatus};
use crate::pipeline::schema::{PipelineSpec, MAX_DAG_EDGES, MAX_DAG_JOBS};
use crate::state::JobRunState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagPlan {
    pub topo_order: Vec<String>,
    pub layers: Vec<Vec<String>>,
    pub dependencies: BTreeMap<String, Vec<String>>,
    pub dependents: BTreeMap<String, Vec<String>>,
    pub roots: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DagTransitions {
    pub to_queue: Vec<String>,
    pub to_skip: Vec<String>,
}

pub trait DagPlanner: Send + Sync {
    /// Validates references, rejects self-loops and cycles via Kahn's algorithm,
    /// enforces v1 limits (`<= 128` jobs, `<= 512` edges), and computes `DagPlan`.
    fn plan(&self, spec: &PipelineSpec) -> Result<DagPlan, CoreError>;

    /// Computes newly eligible `blocked -> queued` and `blocked -> skipped` job IDs.
    fn evaluate_transitions(
        &self,
        plan: &DagPlan,
        spec: &PipelineSpec,
        states: &BTreeMap<String, JobRunState>,
        ctx: &ExprContext,
    ) -> DagTransitions;
}

#[derive(Debug, Default, Clone)]
pub struct KahnDagPlanner;

impl DagPlanner for KahnDagPlanner {
    fn plan(&self, spec: &PipelineSpec) -> Result<DagPlan, CoreError> {
        if spec.jobs.len() > MAX_DAG_JOBS {
            return Err(CoreError::validation(format!(
                "pipeline exceeds max {MAX_DAG_JOBS} jobs (got {})",
                spec.jobs.len()
            )));
        }

        let mut dependencies: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
        let mut edge_count = 0usize;

        for job_id in spec.jobs.keys() {
            dependencies.insert(job_id.clone(), Vec::new());
            dependents.insert(job_id.clone(), Vec::new());
            indegree.insert(job_id.clone(), 0);
        }

        for (job_id, job) in &spec.jobs {
            let mut seen = BTreeSet::new();
            for dep in &job.needs {
                if dep == job_id {
                    return Err(CoreError::CycleDetected {
                        cycle: vec![job_id.clone(), job_id.clone()],
                    });
                }
                if !spec.jobs.contains_key(dep) {
                    return Err(CoreError::validation_field(
                        format!("jobs.{job_id}.needs"),
                        format!("references undefined job '{dep}'"),
                    ));
                }
                if !seen.insert(dep.as_str()) {
                    continue;
                }
                edge_count += 1;
                if edge_count > MAX_DAG_EDGES {
                    return Err(CoreError::validation(format!(
                        "pipeline exceeds max {MAX_DAG_EDGES} DAG edges"
                    )));
                }
                if let Some(d) = dependencies.get_mut(job_id) {
                    d.push(dep.clone());
                }
                if let Some(d) = dependents.get_mut(dep) {
                    d.push(job_id.clone());
                }
                if let Some(deg) = indegree.get_mut(job_id) {
                    *deg += 1;
                }
            }
        }

        for list in dependencies.values_mut() {
            list.sort();
        }
        for list in dependents.values_mut() {
            list.sort();
        }

        // BTreeSet yields lexicographical tie-breaking for deterministic layers.
        let mut current_wave: BTreeSet<String> = indegree
            .iter()
            .filter(|&(_, deg)| *deg == 0)
            .map(|(id, _)| id.clone())
            .collect();
        let roots: Vec<String> = current_wave.iter().cloned().collect();

        let mut topo_order = Vec::with_capacity(spec.jobs.len());
        let mut layers = Vec::new();

        while !current_wave.is_empty() {
            let wave: Vec<String> = current_wave.iter().cloned().collect();
            let mut next_wave = BTreeSet::new();
            for node in &wave {
                topo_order.push(node.clone());
                if let Some(children) = dependents.get(node) {
                    for child in children {
                        if let Some(deg) = indegree.get_mut(child) {
                            *deg -= 1;
                            if *deg == 0 {
                                next_wave.insert(child.clone());
                            }
                        }
                    }
                }
            }
            layers.push(wave);
            current_wave = next_wave;
        }

        if topo_order.len() != spec.jobs.len() {
            let cycle = find_cycle_path(&dependencies, &indegree);
            return Err(CoreError::CycleDetected { cycle });
        }

        Ok(DagPlan {
            topo_order,
            layers,
            dependencies,
            dependents,
            roots,
        })
    }

    fn evaluate_transitions(
        &self,
        plan: &DagPlan,
        spec: &PipelineSpec,
        states: &BTreeMap<String, JobRunState>,
        ctx: &ExprContext,
    ) -> DagTransitions {
        let mut out = DagTransitions::default();

        for job_id in &plan.topo_order {
            if states.get(job_id).copied() != Some(JobRunState::Blocked) {
                continue;
            }
            let deps = plan
                .dependencies
                .get(job_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let dep_states: Vec<JobRunState> =
                deps.iter().filter_map(|d| states.get(d).copied()).collect();
            if dep_states.len() != deps.len() || !dep_states.iter().all(JobRunState::is_terminal) {
                continue;
            }

            let status = ExprStatus::from_job_states(&dep_states);
            let mut job_ctx = ctx.clone();
            job_ctx.status = status;

            let cond = spec
                .jobs
                .get(job_id)
                .and_then(|j| j.condition.as_deref())
                .unwrap_or("success()");

            let should_run = evaluate_expression(cond, &job_ctx).unwrap_or(false);
            if should_run {
                out.to_queue.push(job_id.clone());
            } else {
                out.to_skip.push(job_id.clone());
            }
        }

        out
    }
}

fn find_cycle_path(
    dependencies: &BTreeMap<String, Vec<String>>,
    indegree: &BTreeMap<String, usize>,
) -> Vec<String> {
    let remaining: BTreeSet<String> = indegree
        .iter()
        .filter(|&(_, deg)| *deg > 0)
        .map(|(k, _)| k.clone())
        .collect();

    let mut stack = Vec::new();
    let mut visited = BTreeSet::new();

    for start in &remaining {
        if let Some(cycle) = dfs_cycle(start, &remaining, dependencies, &mut stack, &mut visited) {
            return cycle;
        }
    }
    remaining.into_iter().collect()
}

fn dfs_cycle(
    node: &str,
    remaining: &BTreeSet<String>,
    dependencies: &BTreeMap<String, Vec<String>>,
    stack: &mut Vec<String>,
    visited: &mut BTreeSet<String>,
) -> Option<Vec<String>> {
    if let Some(pos) = stack.iter().position(|n| n == node) {
        let mut cycle = stack[pos..].to_vec();
        cycle.push(node.to_string());
        cycle.reverse();
        return Some(cycle);
    }
    if visited.contains(node) {
        return None;
    }
    visited.insert(node.to_string());
    stack.push(node.to_string());
    if let Some(deps) = dependencies.get(node) {
        for dep in deps {
            if remaining.contains(dep) {
                if let Some(cycle) = dfs_cycle(dep, remaining, dependencies, stack, visited) {
                    return Some(cycle);
                }
            }
        }
    }
    stack.pop();
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::parser::{PipelineParser, SerdeYamlParser};

    fn parse(yaml: &str) -> PipelineSpec {
        SerdeYamlParser.parse(yaml).unwrap().spec
    }

    #[test]
    fn computes_deterministic_diamond_layers() {
        let spec = parse(
            r#"
schema_version: 1
name: diamond
on:
  manual:
    enabled: true
jobs:
  a:
    steps: [{ id: s, name: s, run: "echo a" }]
  b:
    needs: [a]
    steps: [{ id: s, name: s, run: "echo b" }]
  c:
    needs: [a]
    steps: [{ id: s, name: s, run: "echo c" }]
  d:
    needs: [b, c]
    steps: [{ id: s, name: s, run: "echo d" }]
"#,
        );
        let plan = KahnDagPlanner.plan(&spec).unwrap();
        assert_eq!(plan.roots, vec!["a"]);
        assert_eq!(plan.layers, vec![vec!["a"], vec!["b", "c"], vec!["d"]]);
        assert_eq!(plan.topo_order, vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn detects_self_and_multi_node_cycles() {
        let self_cycle = parse(
            r#"
schema_version: 1
name: self-cycle
on:
  manual:
    enabled: true
jobs:
  a:
    needs: [a]
    steps: [{ id: s, name: s, run: "echo a" }]
"#,
        );
        assert!(matches!(
            KahnDagPlanner.plan(&self_cycle),
            Err(CoreError::CycleDetected { .. })
        ));

        let multi = parse(
            r#"
schema_version: 1
name: multi-cycle
on:
  manual:
    enabled: true
jobs:
  a:
    needs: [c]
    steps: [{ id: s, name: s, run: "echo a" }]
  b:
    needs: [a]
    steps: [{ id: s, name: s, run: "echo b" }]
  c:
    needs: [b]
    steps: [{ id: s, name: s, run: "echo c" }]
"#,
        );
        assert!(matches!(
            KahnDagPlanner.plan(&multi),
            Err(CoreError::CycleDetected { .. })
        ));
    }

    #[test]
    fn propagates_skipped_except_always_and_failure() {
        let spec = parse(
            r#"
schema_version: 1
name: prop
on:
  manual:
    enabled: true
jobs:
  build:
    steps: [{ id: s, name: s, run: "exit 1" }]
  deploy:
    needs: [build]
    steps: [{ id: s, name: s, run: "echo deploy" }]
  notify:
    needs: [build]
    if: failure()
    steps: [{ id: s, name: s, run: "echo fail" }]
  cleanup:
    needs: [build]
    if: always()
    steps: [{ id: s, name: s, run: "echo clean" }]
"#,
        );
        let plan = KahnDagPlanner.plan(&spec).unwrap();
        let mut states = BTreeMap::new();
        states.insert("build".to_string(), JobRunState::TimedOut);
        states.insert("deploy".to_string(), JobRunState::Blocked);
        states.insert("notify".to_string(), JobRunState::Blocked);
        states.insert("cleanup".to_string(), JobRunState::Blocked);

        let ctx = ExprContext {
            status: ExprStatus::Success,
            env: BTreeMap::new(),
            inputs: BTreeMap::new(),
            steps: BTreeMap::new(),
            needs: BTreeMap::new(),
            trigger_type: "manual".to_string(),
            trigger_ref_name: "main".to_string(),
        };
        let tr = KahnDagPlanner.evaluate_transitions(&plan, &spec, &states, &ctx);
        assert_eq!(tr.to_skip, vec!["deploy"]);
        assert_eq!(tr.to_queue, vec!["cleanup", "notify"]);
    }
}
