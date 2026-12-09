# Contributing to NetWeevil

This document tells you how to set up a development environment, which checks
to run, and how to send a change.

## Set up the development environment

1. Install Rust with rustup. `Cargo.toml` gives the minimum version.
2. Clone the repository.
3. Build the workspace and run the tests with `cargo test`. The tests use
   fixtures in the repository. They do not need datasets.

4. Optional: install Node.js 22 and pnpm to work on the web console in
   `frontend/`.
5. Optional: install Python 3 to run the scripts and the script tests.
6. Optional: install [uv](https://docs.astral.sh/uv/) to build the
   documentation site.
7. Optional: download the sample datasets for end-to-end work. Follow
   [`datasets/README.md`](https://github.com/elqniemi/netweevil/blob/main/datasets/README.md).

The [Quickstart](https://github.com/elqniemi/netweevil/blob/main/README.md#quickstart) imports a dataset and starts the API.

## Run the checks

Run all checks with one command before you open a pull request:

```bash
scripts/check.sh
```

CI runs the same script. To run one group, give its name: `rust`, `python`,
`frontend` or `docs`. The script header lists what each group checks.

The checks enforce these rules, so this guide does not repeat them:

- Rust format, clippy without warnings, and the tests.
- `docs/api/openapi.yaml` agrees with the API router.
- `docs/cli/reference.md` agrees with the `--help` output. Run
  `scripts/gen_cli_reference.sh` to write it again.
- The crate graph in the [Architecture](https://github.com/elqniemi/netweevil/blob/main/docs/concepts/architecture.md)
  page agrees with the `Cargo.toml` files. A new dependency between crates
  needs a new edge in that graph.
- QGIS plugin modules use `qgis_plugin/netweevil_qgis/compat.py` for each
  Qt 5/Qt 6 and QGIS 3/QGIS 4 difference.
- No local state and no large file is in version control.
- Commit subjects: 72 characters or less, a capital letter first, no period
  at the end, and no type prefix such as `feat:`.

If you change the QGIS plugin, also load the package from `dist/` in QGIS 3
and QGIS 4 when you can.

## Rules that the checks cannot enforce

- **Keep results exact.** Do not add budgets or heuristics that can give a
  path that is not optimal. The accelerated engine (CCH) must give the same
  costs as the exact engine. Add an equivalence test against the exact engine
  for each new fast path.
- Put behavior in the crate that owns it, so that the CLI and the API give
  the same result. The Architecture page says what each crate owns.
- When you change CLI or API behavior, update the documentation pages and the
  `examples/` files for the commands and requests that change.
- Add focused tests in the crate that owns the behavior. For routing, profile
  and query changes, use the `examples/` fixtures when possible.
- Write documentation in ASD-STE100 Simplified Technical English: short
  sentences, active voice, and one instruction in each step.
- Write the commit subject in the imperative mood, for example
  `Serve a dedicated readiness probe on /readyz`. Use the body to tell why
  the change is necessary. Make one commit for each logical change.

## Send a pull request

1. Make a branch from `main`.
2. Keep the pull request on one topic.
3. Describe what changed and why.
4. For a performance claim, give the dataset, the hardware, and the values
   before and after the change.
5. Make sure that `scripts/check.sh` passes.

Maintainers squash-merge pull requests, unless the branch history has a
deliberate structure.

## Report a problem

Use the issue templates. For a bug, give a minimal reproduction:

- the dataset or a public extract,
- the profile,
- the request,
- the result that you saw and the result that you expected.

Report security problems as [SECURITY.md](https://github.com/elqniemi/netweevil/blob/main/SECURITY.md) describes.

## License of contributions

Your contributions are available under the MIT license and the Apache License
2.0, the same as the repository. See [LICENSE](https://github.com/elqniemi/netweevil/blob/main/LICENSE).
