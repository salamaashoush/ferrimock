#!/usr/bin/env bash
# Release helper: bumps every version and internal pin the release pipeline
# publishes, verifies zero version skew, generates the changelog, commits,
# and tags. The tag push triggers the GitHub Actions release workflow, whose
# create-release job runs `./scripts/release.sh --verify-pins "$TAG_VERSION"`
# to guarantee every Cargo and npm manifest & internal pin agrees with the tag.
#
# Usage:
#   ./scripts/release.sh <patch|minor|major>
#   ./scripts/release.sh --verify-pins [expected-version]

set -euo pipefail
cd "$(dirname "$0")/.."

run_pin_tool() {
    local mode="$1"
    local target_version="${2:-}"
    MODE="$mode" TARGET_VERSION="$target_version" python3 - <<'EOF'
import json
import os
import re
import sys

mode = os.environ["MODE"]
target_version = os.environ.get("TARGET_VERSION", "").strip()

INTERNAL_CRATES = (
    "ferrimock",
    "ferrimock-verify",
    "ferrimock-ops",
    "ferrimock-cli",
    "ferrimock-ml",
    "ferrimock-napi",
)

# Each workspace crate manifest and the internal deps that MUST carry an
# explicit registry version pin. Any other internal dep in these files that
# happens to specify `version = "..."` is also unconditionally rewritten and
# verified against the workspace version.
CARGO_MANIFESTS = {
    "crates/ferrimock-verify/Cargo.toml": ("ferrimock",),
    "crates/ferrimock-ops/Cargo.toml": ("ferrimock", "ferrimock-verify"),
    "crates/ferrimock-cli/Cargo.toml": ("ferrimock", "ferrimock-ops", "ferrimock-verify"),
    "crates/ferrimock-ml/Cargo.toml": ("ferrimock",),
    "crates/ferrimock-napi/Cargo.toml": ("ferrimock-verify",),
}

NPM_MANIFESTS = (
    "crates/ferrimock-napi/package.json",
    "crates/ferrimock-cli/npm-shim/package.json",
    "packages/core/package.json",
    "packages/playwright/package.json",
)

NPM_DEP_SECTIONS = ("dependencies", "peerDependencies", "optionalDependencies")
NAPI_INDEX_JS = "crates/ferrimock-napi/index.js"


def is_internal_npm_pkg(name: str) -> bool:
    return name == "ferrimock" or name.startswith("@ferrimock/")


def read_workspace_version(cargo_src: str) -> str:
    m = re.search(
        r'(?ms)^\[workspace\.package\]\s*$.*?^version\s*=\s*"([^"]+)"',
        cargo_src,
    )
    if not m:
        raise SystemExit("Cargo.toml: [workspace.package] version not found")
    return m.group(1)


def set_workspace_version(cargo_src: str, new: str) -> str:
    def repl(match: re.Match[str]) -> str:
        return f'{match.group(1)}{new}{match.group(3)}'

    updated, n = re.subn(
        r'(?ms)(^\[workspace\.package\]\s*$.*?^version\s*=\s*")([^"]+)(")',
        repl,
        cargo_src,
        count=1,
    )
    if n != 1:
        raise SystemExit("Cargo.toml: failed to update [workspace.package] version")
    return updated


def iter_internal_cargo_dep_lines(src: str):
    """Yield (line_idx, crate_name, version_or_none) for internal dep declarations."""
    dep_pattern = re.compile(
        r'^\s*(' + "|".join(re.escape(c) for c in INTERNAL_CRATES) + r')\s*=\s*(.+)$'
    )
    in_deps_section = False
    for idx, line in enumerate(src.splitlines()):
        stripped = line.strip()
        if stripped.startswith("["):
            section = stripped.strip("[]").strip()
            in_deps_section = section.endswith("dependencies")
            continue
        if not in_deps_section or stripped.startswith("#"):
            continue
        m = dep_pattern.match(line)
        if not m:
            continue
        crate_name = m.group(1)
        rhs = m.group(2)
        ver_match = re.search(r'\bversion\s*=\s*"([^"]+)"', rhs)
        if ver_match:
            yield idx, crate_name, ver_match.group(1)
        else:
            # Handle plain string dep syntax: ferrimock = "0.11.0"
            str_match = re.match(r'^"([^"]+)"', rhs.strip())
            yield idx, crate_name, (str_match.group(1) if str_match else None)


def rewrite_cargo_manifest(path: str, required_deps: tuple[str, ...], new: str) -> None:
    src = open(path, encoding="utf-8").read()
    lines = src.splitlines(keepends=True)
    dep_pattern = re.compile(
        r'^(\s*)(' + "|".join(re.escape(c) for c in INTERNAL_CRATES) + r')(\s*=\s*)(.+?)(\r?\n?)$'
    )
    in_deps_section = False
    updated_deps: set[str] = set()

    for idx, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("["):
            section = stripped.strip("[]").strip()
            in_deps_section = section.endswith("dependencies")
            continue
        if not in_deps_section or stripped.startswith("#"):
            continue
        m = dep_pattern.match(line)
        if not m:
            continue
        indent, crate_name, eq, rhs, eol = m.groups()
        # Unconditionally rewrite any existing version = "..." pin regardless of old value.
        new_rhs, n = re.subn(
            r'(\bversion\s*=\s*")[^"]+(")',
            rf'\g<1>{new}\g<2>',
            rhs,
            count=1,
        )
        if n == 1:
            lines[idx] = f"{indent}{crate_name}{eq}{new_rhs}{eol}"
            updated_deps.add(crate_name)
        elif re.match(r'^"[^"]+"', rhs.strip()):
            new_rhs = re.sub(r'^"[^"]+"', f'"{new}"', rhs.strip(), count=1)
            lines[idx] = f"{indent}{crate_name}{eq}{new_rhs}{eol}"
            updated_deps.add(crate_name)

    missing = [d for d in required_deps if d not in updated_deps]
    if missing:
        raise SystemExit(
            f"{path}: missing required internal version pin(s): {', '.join(missing)}"
        )

    with open(path, "w", encoding="utf-8") as f:
        f.writelines(lines)
    print(f"bumped {path}")


def verify_pins(expected: str) -> int:
    errors: list[str] = []

    cargo_src = open("Cargo.toml", encoding="utf-8").read()
    ws_version = read_workspace_version(cargo_src)
    if not expected:
        expected = ws_version
    elif ws_version != expected:
        errors.append(
            f"Cargo.toml: [workspace.package] version is {ws_version!r}, expected {expected!r}"
        )

    for path, required_deps in CARGO_MANIFESTS.items():
        src = open(path, encoding="utf-8").read()
        seen_versions: dict[str, str | None] = {}
        for _, crate_name, pinned in iter_internal_cargo_dep_lines(src):
            seen_versions[crate_name] = pinned
            if pinned is not None and pinned != expected:
                errors.append(
                    f"{path}: dependency {crate_name!r} is pinned to {pinned!r}, expected {expected!r}"
                )
        for dep in required_deps:
            if dep not in seen_versions:
                errors.append(f"{path}: required internal dependency {dep!r} not found")
            elif seen_versions[dep] is None:
                errors.append(
                    f"{path}: required internal dependency {dep!r} has no version pin, expected {expected!r}"
                )

    for path in NPM_MANIFESTS:
        with open(path, encoding="utf-8") as f:
            pkg = json.load(f)
        pkg_ver = pkg.get("version")
        if pkg_ver != expected:
            errors.append(f"{path}: version is {pkg_ver!r}, expected {expected!r}")
        for section in NPM_DEP_SECTIONS:
            for name, pinned in pkg.get(section, {}).items():
                if is_internal_npm_pkg(name) and pinned != expected:
                    errors.append(
                        f"{path}: {section}.{name} is pinned to {pinned!r}, expected {expected!r}"
                    )

    if os.path.exists(NAPI_INDEX_JS):
        napi_src = open(NAPI_INDEX_JS, encoding="utf-8").read()
        for m in re.finditer(r"bindingPackageVersion\s*!==\s*'([^']+)'", napi_src):
            if m.group(1) != expected:
                errors.append(
                    f"{NAPI_INDEX_JS}: hardcoded bindingPackageVersion check is {m.group(1)!r}, expected {expected!r}"
                )
                break
        for m in re.finditer(r"expected\s+([0-9]+\.[0-9]+\.[0-9]+[^\s]*)\s+but\s+got", napi_src):
            if m.group(1) != expected:
                errors.append(
                    f"{NAPI_INDEX_JS}: hardcoded version error message expects {m.group(1)!r}, expected {expected!r}"
                )
                break

    if errors:
        print("Pin verification FAILED:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(f"All Cargo and npm internal pins match {expected}")
    return 0


def bump_all(new: str) -> None:
    # 1. Root workspace Cargo.toml
    cargo_src = open("Cargo.toml", encoding="utf-8").read()
    with open("Cargo.toml", "w", encoding="utf-8") as f:
        f.write(set_workspace_version(cargo_src, new))
    print("bumped Cargo.toml")

    # 2. All crate Cargo.toml internal dependency pins (unconditional)
    for path, required_deps in CARGO_MANIFESTS.items():
        rewrite_cargo_manifest(path, required_deps, new)

    # 3. All npm manifests + internal dependency/peerDependency/optionalDependency pins (unconditional)
    for path in NPM_MANIFESTS:
        with open(path, encoding="utf-8") as f:
            pkg = json.load(f)
        pkg["version"] = new
        # Workspace-internal pins must be real versions - npm publishes
        # manifests verbatim, so workspace:* would break consumers.
        # Rewrite unconditionally so drifted pins are always brought back in sync.
        for section in NPM_DEP_SECTIONS:
            deps = pkg.get(section)
            if not isinstance(deps, dict):
                continue
            for name in list(deps.keys()):
                if is_internal_npm_pkg(name):
                    deps[name] = new
        with open(path, "w", encoding="utf-8") as f:
            json.dump(pkg, f, indent=2)
            f.write("\n")
        print(f"bumped {path}")

    # 4. NAPI-RS generated loader hardcoded version checks (used by NAPI_RS_ENFORCE_VERSION_CHECK=1)
    if os.path.exists(NAPI_INDEX_JS):
        napi_src = open(NAPI_INDEX_JS, encoding="utf-8").read()
        napi_updated = re.sub(
            r"(bindingPackageVersion\s*!==\s*')[^']+(')",
            rf"\g<1>{new}\g<2>",
            napi_src,
        )
        napi_updated = re.sub(
            r"(expected\s+)[0-9]+\.[0-9]+\.[0-9]+[^\s]*(\s+but\s+got)",
            rf"\g<1>{new}\g<2>",
            napi_updated,
        )
        if napi_updated != napi_src:
            with open(NAPI_INDEX_JS, "w", encoding="utf-8") as f:
                f.write(napi_updated)
            print(f"bumped {NAPI_INDEX_JS}")


if mode == "verify":
    raise SystemExit(verify_pins(target_version))
elif mode == "bump":
    if not target_version:
        raise SystemExit("bump mode requires TARGET_VERSION")
    bump_all(target_version)
    rc = verify_pins(target_version)
    if rc != 0:
        raise SystemExit(rc)
else:
    raise SystemExit(f"unknown mode: {mode}")
EOF
}

if [[ "${1:-}" == "--verify-pins" ]]; then
    run_pin_tool "verify" "${2:-}"
    exit 0
fi

TYPE="${1:-}"
if [[ -z "$TYPE" ]] || [[ ! "$TYPE" =~ ^(patch|minor|major)$ ]]; then
    echo "Usage: $0 <patch|minor|major> | --verify-pins [expected-version]"
    exit 1
fi

# Ensure clean working directory
if [[ -n "$(git status --porcelain)" ]]; then
    echo "Error: working directory is not clean. Commit changes first."
    exit 1
fi

# Ensure on main branch
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [[ "$BRANCH" != "main" ]]; then
    echo "Error: must be on main branch (currently on ${BRANCH})"
    exit 1
fi

CURRENT_VERSION=$(python3 - <<'EOF'
import re
src = open("Cargo.toml", encoding="utf-8").read()
m = re.search(r'(?ms)^\[workspace\.package\]\s*$.*?^version\s*=\s*"([^"]+)"', src)
if not m:
    raise SystemExit("Cargo.toml: [workspace.package] version not found")
print(m.group(1))
EOF
)
echo "Current version: ${CURRENT_VERSION}"

IFS='.' read -r MAJOR MINOR PATCH <<< "$CURRENT_VERSION"
case "$TYPE" in
    major) MAJOR=$((MAJOR + 1)); MINOR=0; PATCH=0 ;;
    minor) MINOR=$((MINOR + 1)); PATCH=0 ;;
    patch) PATCH=$((PATCH + 1)) ;;
esac
NEW_VERSION="${MAJOR}.${MINOR}.${PATCH}"
echo "New version: ${NEW_VERSION}"

# Every version and internal pin the pipeline publishes, rewritten unconditionally
# in one pass and verified immediately afterward.
run_pin_tool "bump" "$NEW_VERSION"

# Refresh lockfiles for the new workspace versions. bun resolves against
# the public registry regardless of any local corporate npmrc profile.
cargo update --workspace --quiet
echo "Updated Cargo.lock"
NPM_CONFIG_REGISTRY=https://registry.npmjs.org bun install --silent
echo "Updated bun.lock"

# Generate changelog
if command -v git-cliff >/dev/null 2>&1; then
    [[ -f CHANGELOG.md ]] || touch CHANGELOG.md
    PREV_TAG=$(git describe --tags --abbrev=0 2>/dev/null || echo "")
    if [[ -n "$PREV_TAG" ]]; then
        git-cliff "${PREV_TAG}..HEAD" --tag "v${NEW_VERSION}" --prepend CHANGELOG.md
    else
        git-cliff --tag "v${NEW_VERSION}" --output CHANGELOG.md
    fi
    echo "Generated changelog"
else
    echo "Warning: git-cliff not found, skipping changelog generation"
fi

STAGE_FILES=(
    Cargo.toml
    Cargo.lock
    bun.lock
    crates/ferrimock-verify/Cargo.toml
    crates/ferrimock-ops/Cargo.toml
    crates/ferrimock-cli/Cargo.toml
    crates/ferrimock-ml/Cargo.toml
    crates/ferrimock-napi/Cargo.toml
    crates/ferrimock-napi/index.js
    crates/ferrimock-napi/package.json
    crates/ferrimock-cli/npm-shim/package.json
    packages/core/package.json
    packages/playwright/package.json
)
if [[ -f CHANGELOG.md ]]; then
    STAGE_FILES+=(CHANGELOG.md)
fi

git add "${STAGE_FILES[@]}"
git commit -m "chore: release v${NEW_VERSION}"
git tag -a "v${NEW_VERSION}" -m "Release v${NEW_VERSION}"

echo ""
echo "Created tag v${NEW_VERSION}"
echo ""
echo "To trigger the release pipeline:"
echo "  git push && git push --tags"
