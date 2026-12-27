# divvun-worker-proofing

Serves a language's grammar checker and speller from its proofing bundle, the
`<tag>.drb` in its Pahkat package. The package is named for the language's
repository and the file for its language tag: lang-sme's `main/proofing-sme`
holds `se.drb`. The worker replaces divvun-worker-grammar, which this repository
was, and divvun-worker-speller.

## Building

```
cargo build --release
# or, the image, for linux/amd64
just build-docker
```

Besides the worker, the image carries the `pahkat` CLI, the newest
`main/pahkat` on the dev channel when the image is built, checked as CI checks
it: see `docker/fetch-pahkat.sh`.

## Usage

```
divvun-worker-proofing path/to/se.drb
```

`/grammar` runs the bundle's default pipeline and `/speller` the one named
`speller`. The worker refuses to start with a bundle that has no `speller`
pipeline, or whose grammars or models its divvun-runtime cannot read.

## API

- `POST /grammar`: the grammar checker, as divvun-worker-grammar answered at
  `/`. `GET /grammar` is a test page, and `GET /grammar/preferences` lists the
  error tags a client can ignore.
- `POST /speller`: the speller, as divvun-worker-speller answered at `/`. A body
  of `{"text": "..."}` gives `{"text", "results": [{"word", "is_correct",
  "suggestions": [{"value", "weight"}]}]}`: a result for each word, correct
  words with suggestions too, the ten best, best first, a lower weight being
  better. `GET /speller` is a test page.
- `GET /health`: cheap, for liveness and readiness. `GET /health/deep` runs one
  pass through each pipeline, for a startup probe.

A text that makes the tokenizer or CG-3 panic is answered with 500, as may be the
others that it is working on then. The pipeline is loaded again at once, for the
requests that follow. Only if that does not help does `/health` fail, so that
Kubernetes restarts the worker.

Searching for suggestions takes far longer than checking a word: about a tenth
of a second for most, and seconds for a few. So, for each API:

- `MAX_SEARCHES` searches run at once, and other requests wait.
- In `/speller`, each word's suggestion search stops after
  `SPELLER_SEARCH_BUDGET` nodes popped, so a single long word cannot drive the
  search to divvun-fst's 10 million step backstop.
- A body over `MAX_BODY_BYTES` is answered with 413.
- A request that takes over `REQUEST_TIME_LIMIT`, the wait included, is answered
  with 504. It stops at its next word, as it does when its client leaves, or for
  `/grammar` also at the next line of the text.

## Configuration

Environment variables:

`HOST` and `PORT` are read for determining which host and port to use. Defaults
to `localhost:4000`.

`DEFAULT_LANGUAGE` is the language localizations fall back to.

`MAX_SEARCHES` is how many suggestion searches each of `/grammar` and `/speller`
runs at once, 4 by default. A search takes up to about 300 MB while it runs, so
this bounds the worker's memory.

`SPELLER_SEARCH_BUDGET` is how many nodes `/speller` lets a word's suggestion
search pop before it settles for what it has found, 1000000 by default. Without
a cap, a single long word on a looping lexicon can reach divvun-fst's 10 million
step backstop (~850 MB and several seconds); at 1000000, the same word stays
around 115 MB and half a second while keeping the best suggestions on the
heaviest lexicons.

`REQUEST_TIME_LIMIT` is how many seconds a request may take, 60 by default.

`MAX_BODY_BYTES` is how many bytes a request's body may have, 1048576 by
default, which is also where the ingress stops them.

`RUST_LOG` says what is logged, from `info` up without it. At no level does that
include a text that was checked. A text that could not be, or not in time, is
logged once, up to its first 1000 characters, with the reason.

## Kubernetes

The chart in `helm/divvun-worker-proofing` runs one worker per language and
channel. Three values name what it serves:

- `proofing.package`: the Pahkat package, less its repository, such as
  `proofing-sme`.
- `proofing.tag`: the language tag its bundle is named for, such as `se`. It is
  also `DEFAULT_LANGUAGE`, unless `proofing.defaultLanguage` is set.
- `proofing.channel`: `stable`, the default, `testing` or `dev`.

An init container from the same image installs `main/<package>` with `pahkat`
into an `emptyDir` at `/data`, and the worker reads
`/data/root/share/divvun/proofing/<tag>.drb`. The Deployment's
`pahkat.divvun.no/*` annotations ask pahkat-k8s for the package's ConfigMap,
`pahkat.main.<package>.<channel>`, which Reloader watches to restart the worker
when the channel offers another release.

An ingress serving `/grammar/<lang>` and `/speller/<lang>` from one
deployment rewrites the prefix to `/grammar` or `/speller` rather than
stripping it.

k8s-config deploys the chart through `charts/proofing-language`, which pins the
image by digest and the chart by commit.

## Release notes

### 0.3.0

divvun-worker-grammar becomes divvun-worker-proofing: the crate, its binary, the
image `ghcr.io/divvun/divvun-worker-proofing` and the chart
`helm/divvun-worker-proofing`.

**Do not merge this to `main` while CI builds `main` for the live grammar
workers.** Every push to `main` rolls them all to the image it builds, and this
one would break them:

- The grammar API is at `/grammar` and `/grammar/preferences`, no longer at `/`
  and `/preferences`.
- It does not start with their bundles, which have no `speller` pipeline, and
  whose `.bin` grammars older versions of cg3-rs compiled.

So these come first: k8s-config pins the grammar workers to an image already
built and their chart to a commit, both of divvun-worker-grammar, and
divvun-actions stops deploying this repository to them and deploys
divvun-worker-proofing instead.

Bundles must hold what this version reads: a pipeline named `speller` that runs
`spell.suggest`, and grammars compiled by cg3-rs 40d846d or newer.
