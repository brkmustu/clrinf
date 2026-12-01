#!/usr/bin/env python3
"""Publish clrinf workspace crates to the local Cargo registry with strict SemVer no-overwrite enforcement."""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_LOCAL_REG = Path.home() / ".cargo" / "local-registry"
CRATES_IO_INDEX = "https://github.com/rust-lang/crates.io-index"
SEMVER_RE = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$")

CRATES = [
    ("clrinf-core", REPO_ROOT / "core" / "rust" / "crates" / "clrinf-core"),
    ("clrinf-macros", REPO_ROOT / "core" / "rust" / "crates" / "clrinf-macros"),
    ("clrinf-adapters", REPO_ROOT / "core" / "rust" / "crates" / "clrinf-adapters"),
    ("clrinf-parsql", REPO_ROOT / "core" / "rust" / "crates" / "clrinf-parsql"),
    ("clrinf-cli", REPO_ROOT / "core" / "rust" / "crates" / "clrinf-cli"),
    ("clrinf-codegen", REPO_ROOT / "tools" / "clrinf-codegen"),
]

SKIP_DIR_NAMES = {"target", ".git", "node_modules", "__pycache__"}


def build_index_deps(manifest: dict) -> list[dict]:
    deps: list[dict] = []
    sections = [
        ("normal", manifest.get("dependencies", {})),
        ("dev", manifest.get("dev-dependencies", {})),
        ("build", manifest.get("build-dependencies", {})),
    ]
    for kind, table in sections:
        if not isinstance(table, dict):
            continue
        for dep_key, spec in table.items():
            if isinstance(spec, str):
                req = spec
                features = []
                optional = False
                default_features = True
                registry = CRATES_IO_INDEX
                pkg_name = dep_key
            elif isinstance(spec, dict):
                pkg_name = spec.get("package", dep_key)
                req = spec.get("version", "*")
                features = list(spec.get("features", []))
                optional = bool(spec.get("optional", False))
                default_features = bool(spec.get("default-features", True))
                reg_val = spec.get("registry")
                registry = None if reg_val == "local" else CRATES_IO_INDEX
            else:
                continue

            entry = {
                "name": pkg_name,
                "req": req,
                "features": features,
                "optional": optional,
                "default_features": default_features,
                "target": None,
                "kind": kind,
                "registry": registry,
            }
            if pkg_name != dep_key:
                entry["package"] = dep_key
            deps.append(entry)
    return deps


def index_file_path(index_dir: Path, crate_name: str) -> Path:
    lower = crate_name.lower()
    if len(lower) == 1:
        return index_dir / "1" / lower
    if len(lower) == 2:
        return index_dir / "2" / lower
    if len(lower) == 3:
        return index_dir / "3" / lower[0] / lower
    return index_dir / lower[:2] / lower[2:4] / lower


def ignore_filter(_dir: str, names: list[str]) -> list[str]:
    return [n for n in names if n in SKIP_DIR_NAMES or n.endswith(".orig")]


def rewrite_adapters_manifest(staged_cargo: Path, vers: str) -> None:
    text = staged_cargo.read_text(encoding="utf-8")
    new_text, count = re.subn(
        r"clrinf-core\s*=\s*\{[^}]*\}",
        f'clrinf-core = {{ version = "{vers}", registry = "local" }}',
        text,
    )
    if count != 1:
        raise RuntimeError(f"Expected 1 clrinf-core dependency in {staged_cargo}, rewrote {count}")
    staged_cargo.write_text(new_text, encoding="utf-8", newline="\n")


def rewrite_parsql_manifest(staged_cargo: Path, vers: str) -> None:
    text = staged_cargo.read_text(encoding="utf-8")
    new_text, count_core = re.subn(
        r"(?m)^(?P<indent>[ \t]*)clrinf-core\s*=\s*\{[^}]*\}",
        rf'\g<indent>clrinf-core = {{ version = "{vers}", registry = "local" }}',
        text,
    )
    new_text, count_adapters = re.subn(
        r"(?m)^(?P<indent>[ \t]*)clrinf-adapters\s*=\s*\{[^}]*\}",
        rf'\g<indent>clrinf-adapters = {{ version = "{vers}", registry = "local", default-features = false, optional = true }}',
        new_text,
    )
    if count_core != 1 or count_adapters != 1:
        raise RuntimeError(
            f"Expected 1 clrinf-core and 1 clrinf-adapters dependency in {staged_cargo}, got {count_core}/{count_adapters}"
        )

    for parsql_dep in ("parsql-core", "parsql-sqlite", "parsql-deadpool-postgres", "parsql-scramdb"):
        def _add_local_registry(match: re.Match[str]) -> str:
            indent = match.group("indent")
            str_ver = match.group("str_ver")
            if str_ver is not None:
                return f'{indent}{parsql_dep} = {{ version = "{str_ver}", registry = "local" }}'
            inner = match.group("inner").strip().rstrip(", ")
            if re.search(r"\bregistry\s*=", inner):
                return match.group(0)
            if not inner:
                return f'{indent}{parsql_dep} = {{ registry = "local" }}'
            return f'{indent}{parsql_dep} = {{ {inner}, registry = "local" }}'

        new_text, count_p = re.subn(
            rf'(?m)^(?P<indent>[ \t]*){re.escape(parsql_dep)}\s*=\s*(?:\{{(?P<inner>[^}}]*)\}}|"(?P<str_ver>[^"]*)")',
            _add_local_registry,
            new_text,
        )
        if count_p != 1:
            raise RuntimeError(
                f"Expected 1 {parsql_dep} dependency in {staged_cargo}, rewrote {count_p}"
            )

    staged_cargo.write_text(new_text, encoding="utf-8", newline="\n")


def check_preflight(crates_dir: Path, index_dir: Path, allow_overwrite: bool) -> dict[str, str]:
    versions: dict[str, str] = {}
    conflicts: list[str] = []

    for crate_name, src_dir in CRATES:
        manifest_raw = tomllib.loads((src_dir / "Cargo.toml").read_text(encoding="utf-8"))
        vers = str(manifest_raw["package"]["version"])
        if not SEMVER_RE.match(vers):
            raise RuntimeError(f"Invalid SemVer version '{vers}' in {src_dir / 'Cargo.toml'}")
        versions[crate_name] = vers

        if not allow_overwrite:
            crate_archive = crates_dir / f"{crate_name}-{vers}.crate"
            if crate_archive.exists():
                conflicts.append(f"Archive already exists: {crate_archive}")

            idx_path = index_file_path(index_dir, crate_name)
            if idx_path.exists():
                for line in idx_path.read_text(encoding="utf-8").splitlines():
                    if not line.strip():
                        continue
                    obj = json.loads(line)
                    if obj.get("vers") == vers:
                        conflicts.append(f"Index entry already contains {crate_name} v{vers} ({idx_path})")
                        break

    unique_versions = set(versions.values())
    if len(unique_versions) != 1:
        raise RuntimeError(f"Workspace crate versions mismatch: {versions}")

    if conflicts:
        details = "\n  - ".join(conflicts)
        raise SystemExit(
            "ERROR: Refusing to overwrite already published crate version(s).\n"
            f"Bump patch/minor version (e.g. 0.1.5) or pass --allow-overwrite explicitly.\n  - {details}"
        )

    return versions


def main() -> None:
    parser = argparse.ArgumentParser(description="Publish clrinf workspace crates to Cargo local registry.")
    parser.add_argument(
        "--registry",
        type=Path,
        default=DEFAULT_LOCAL_REG,
        help="Path to local registry root (default: ~/.cargo/local-registry)",
    )
    parser.add_argument(
        "--allow-overwrite",
        action="store_true",
        help="Allow overwriting an already published version (disabled by default to keep Cargo cache valid).",
    )
    args = parser.parse_args()

    local_reg: Path = args.registry
    crates_dir = local_reg / "crates"
    index_dir = local_reg / "index"

    crates_dir.mkdir(parents=True, exist_ok=True)
    if not (index_dir / ".git").exists():
        raise RuntimeError(f"Expected git index repo at {index_dir}")

    check_preflight(crates_dir, index_dir, args.allow_overwrite)

    with tempfile.TemporaryDirectory(prefix="clrinf_stage_") as tmp:
        tmp_path = Path(tmp)
        published_summary = []

        for crate_name, src_dir in CRATES:
            manifest_raw = tomllib.loads((src_dir / "Cargo.toml").read_text(encoding="utf-8"))
            vers = manifest_raw["package"]["version"]
            pkg_dir_name = f"{crate_name}-{vers}"
            stage_dir = tmp_path / pkg_dir_name
            shutil.copytree(src_dir, stage_dir, ignore=ignore_filter)

            if crate_name == "clrinf-adapters":
                rewrite_adapters_manifest(stage_dir / "Cargo.toml", vers)
            elif crate_name == "clrinf-parsql":
                rewrite_parsql_manifest(stage_dir / "Cargo.toml", vers)

            staged_manifest = tomllib.loads((stage_dir / "Cargo.toml").read_text(encoding="utf-8"))

            crate_archive = crates_dir / f"{pkg_dir_name}.crate"
            with tarfile.open(crate_archive, "w:gz") as tf:
                for root, dirs, files in os.walk(stage_dir):
                    dirs.sort()
                    files.sort()
                    root_p = Path(root)
                    for fname in files:
                        fpath = root_p / fname
                        rel = fpath.relative_to(tmp_path).as_posix()
                        tf.add(fpath, arcname=rel, recursive=False)

            cksum = hashlib.sha256(crate_archive.read_bytes()).hexdigest()
            features_map = staged_manifest.get("features", {})
            index_entry = {
                "name": crate_name,
                "vers": vers,
                "deps": build_index_deps(staged_manifest),
                "cksum": cksum,
                "features": {},
                "features2": features_map,
                "yanked": False,
                "links": None,
                "v": 2,
            }

            idx_path = index_file_path(index_dir, crate_name)
            idx_path.parent.mkdir(parents=True, exist_ok=True)
            existing_lines = []
            if idx_path.exists():
                for line in idx_path.read_text(encoding="utf-8").splitlines():
                    if not line.strip():
                        continue
                    obj = json.loads(line)
                    if obj.get("vers") != vers:
                        existing_lines.append(line.strip())
            existing_lines.append(json.dumps(index_entry, separators=(",", ":")))
            with open(idx_path, "w", encoding="utf-8", newline="\n") as f:
                for line in existing_lines:
                    f.write(line + "\n")

            published_summary.append((crate_name, vers, crate_archive.name, cksum[:12], str(idx_path)))

    subprocess.run(["git", "-C", str(index_dir), "add", "-A"], check=True)
    status = subprocess.run(
        ["git", "-C", str(index_dir), "status", "--porcelain"],
        check=True,
        capture_output=True,
        text=True,
    )
    if status.stdout.strip():
        pub_ver = published_summary[0][1] if published_summary else "unknown"
        subprocess.run(
            ["git", "-C", str(index_dir), "commit", "-m", f"Publish clrinf v{pub_ver} workspace crates"],
            check=True,
        )
    else:
        print("Index already up to date (no changes to commit).")

    for name, vers, arc, sha, idx in published_summary:
        print(f"PUBLISHED {name} v{vers} -> {arc} (sha256:{sha}...) | index: {idx}")


if __name__ == "__main__":
    main()
