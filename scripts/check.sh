#!/usr/bin/env bash
# Run the repository checks. CI runs the same script.
#
# Usage:
#   scripts/check.sh                  # every check
#   scripts/check.sh rust python      # only the named checks
#
# Checks:
#   rust      format, clippy with warnings as errors, and the tests. The tests
#             include the OpenAPI/router comparison, the crate graph and the
#             CLI reference page (crates/cli/tests/repo_policy.rs).
#   python    scripts/test_*.py: QGIS Qt 5/6 lint, tracked files, commit
#             subjects, a CHANGELOG.md entry for user-facing changes, and the
#             plugin package.
#   frontend  web console typecheck and tests.
#   docs      strict MkDocs build.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${repo_root}"

run() {
  printf '\n==> %s\n' "$*"
  "$@"
}

check_rust() {
  run cargo fmt --all -- --check
  run cargo clippy --workspace --all-targets -- -D warnings
  run cargo test --workspace
}

check_python() {
  if python3 -c 'import numpy, osgeo' 2>/dev/null; then
    run python3 -m unittest discover -s scripts -p 'test_*.py'
  else
    echo "numpy or GDAL is not installed: skipping the Hong Kong script tests"
    (cd scripts && run python3 -m unittest test_repo_policy)
    # The QGIS plugin tests need neither. Those that need Qt skip without it.
    run python3 -m unittest discover -s scripts -p 'test_qgis_*.py'
  fi
  run scripts/package_qgis_plugin.sh
}

check_frontend() {
  run pnpm --dir frontend install --frozen-lockfile
  # Console tests import the shared transit editor from web/src.
  run pnpm --dir web install --frozen-lockfile
  run pnpm --dir frontend typecheck
  run pnpm --dir frontend test
}

check_docs() {
  run uvx --with-requirements docs/requirements.txt mkdocs build --strict
}

if [[ $# -eq 0 ]]; then
  set -- rust python frontend docs
fi
for check in "$@"; do
  case "${check}" in
    rust | python | frontend | docs) "check_${check}" ;;
    *)
      echo "unknown check: ${check} (use rust, python, frontend or docs)" >&2
      exit 2
      ;;
  esac
done
printf '\nAll checks passed: %s\n' "$*"
