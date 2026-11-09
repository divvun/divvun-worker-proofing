# divvun-worker-proofing

Serves a language's grammar checker and speller from its proofing bundle, the
`<tag>.drb` of the Pahkat package `main/proofing-<tag>`.

## Building

This must be built using `just` due to complex linking requirements.

```
just build-macos
# or
just build-linux
```

The image (`just build-docker`) is built for linux/amd64. Besides the worker it
carries the `pahkat` CLI, the newest `main/pahkat` on the dev channel when the
image is built, checked as CI checks it: see `docker/fetch-pahkat.sh`.

## Usage

```
divvun-worker-proofing path/to/se.drb
```

## API

- `POST /grammar`: the grammar checker, as divvun-worker-grammar answered at
  `/`. `GET /grammar` is a test page, and `GET /grammar/preferences` lists the
  error tags a client can ignore.
- `POST /speller`: the speller, as divvun-worker-speller answered at `/`: a
  body of `{"text": "..."}` gives `{"text", "results": [{"word", "is_correct",
  "suggestions": [{"value", "weight"}]}]}`, a result for each word. It runs
  the bundle's pipeline named `speller`, its spelling stages without the
  grammar checker's, and a word is misspelt where that reports an error over
  it; a suggestion's weight is its rank in the pipeline's order, lowest
  first. `GET /speller` is a test page.
- `GET /health`: cheap, for liveness and readiness. `GET /health/deep` runs
  one pass through each pipeline, for a startup probe.

`/grammar` runs the bundle's default pipeline. The worker refuses to start
with a bundle that has no `speller` pipeline.

## Configuration

Environment variables:

`HOST` and `PORT` are read for determining which host and port to use. Defaults
to `localhost:4000`.

`DEFAULT_LANGUAGE` is the language localizations fall back to.

## Kubernetes

The chart in `helm/divvun-worker-proofing` runs one worker per language and
channel (`proofing.tag`, `proofing.channel`). An init container from the same
image installs `main/proofing-<tag>` with `pahkat` into an `emptyDir` at
`/data`, and the worker reads `/data/root/share/divvun/proofing/<tag>.drb`.
The Deployment's `pahkat.divvun.no/*` annotations ask pahkat-k8s for the
package's ConfigMap, which Reloader watches to restart the worker when the
channel offers another release.

An ingress serving `/grammar/<lang>` and `/speller/<lang>` from one
deployment rewrites the prefix to `/grammar` or `/speller` rather than
stripping it.
