# divvun-worker-grammar

## Building

This must be built using `just` due to complex linking requirements.

```
just build-macos
# or
just build-linux
```

## Usage

```
divvun-worker-grammar path/to/some.drb
```

A run of more than 250 characters without whitespace, such as encoded data, is
no word. It stays in the text that is answered, but is not checked.

## Configuration

Environment variables:

`HOST` and `PORT` are read for determining which host and port to use. Defaults
to `localhost:4000`.

`RUST_LOG` says what is logged, from `info` up without it. At no level does that
include a text that was checked, only the start of one that could not be.
