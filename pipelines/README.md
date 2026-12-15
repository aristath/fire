# Pipeline definitions

fire's AI pipeline is defined here as data: one JSON file per pipeline
(`*.json`; anything else in this directory is ignored). Until a real
pipeline is defined, the `pipeline_cycle` job is a fast no-op ("nothing to
do").

The mechanism — chains, stages, instances, artifacts, gating, freshness, and
every field the format accepts — is documented in `src/pipeline.rs`. A
definition needs, per stage, a prompt file (in this directory, by relative
path) and the artifacts the stage must produce; JSON artifacts also need a
JSON Schema file.
