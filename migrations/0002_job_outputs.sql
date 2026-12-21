-- Add per-job outputs storage for GitHub Actions-style steps/needs output passing.
ALTER TABLE job_runs ADD COLUMN outputs_json TEXT NOT NULL DEFAULT '{}';
