"""Shared validation for native wheels and their acceptance receipts."""
import base64
import csv
from email.parser import Parser
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[2]
EXPECTED_METADATA_VERSION = "2.5"
EXPECTED_LICENSE_EXPRESSION = "LicenseRef-MITNC-1.0"
EXPECTED_RUST_STDLIB_NOTICE = "licenses/rust-standard-library/COPYRIGHT-library.html"
EXPECTED_NATIVE_REGEXP_NOTICE = "licenses/native-regexp-NOTICES.txt"
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
WINDOWS_DRIVE_RE = re.compile(r"^[A-Za-z]:")
GLOB_META_RE = re.compile(r"[*?\[\]]")
PYPA_GLOB_SAFE_RE = re.compile(r"[^A-Za-z0-9_./-]")
SINGLE_USE_METADATA_FIELDS = frozenset({
    "metadata-version",
    "name",
    "version",
    "summary",
    "description",
    "description-content-type",
    "keywords",
    "home-page",
    "download-url",
    "author",
    "author-email",
    "maintainer",
    "maintainer-email",
    "license",
    "license-expression",
    "requires-python",
})
MULTI_USE_METADATA_FIELDS = frozenset({
    "platform",
    "supported-platform",
    "classifier",
    "requires",
    "provides",
    "obsoletes",
    "requires-dist",
    "provides-dist",
    "obsoletes-dist",
    "requires-external",
    "project-url",
    "provides-extra",
    "dynamic",
    "license-file",
    "import-name",
    "import-namespace",
})
RECOGNIZED_METADATA_FIELDS = SINGLE_USE_METADATA_FIELDS | MULTI_USE_METADATA_FIELDS
TAGS = {
    "linux-x64": "manylinux_2_28_x86_64",
    "linux-arm64": "manylinux_2_28_aarch64",
    "windows-x64": "win_amd64",
    "darwin-arm64": "macosx_14_0_arm64",
    "darwin-x64": "macosx_14_0_x86_64",
}


def product_version():
    return re.search(r'^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text(encoding="utf-8"), re.M)[1]


def python_version(product):
    match = re.fullmatch(r'(3\.\d+\.\d+)(?:-(alpha|beta|rc|dev)\.(\d+))?', product)
    if not match:
        raise ValueError("Invalid product version")
    base, kind, number = match.groups()
    return base + ({"alpha": "a", "beta": "b", "rc": "rc", "dev": ".dev"}[kind] + number if kind else "")


def sha(path):
    with open(path, "rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def write(path, value):
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    Path(path).write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def is_safe_segment(value):
    return (
        isinstance(value, str)
        and bool(value)
        and value == value.strip()
        and value not in (".", "..")
        and "/" not in value
        and "\\" not in value
        and "\x00" not in value
        and "\r" not in value
        and "\n" not in value
    )


def is_safe_relpath(value):
    if (
        not isinstance(value, str)
        or not value
        or value != value.strip()
        or value.startswith("/")
        or value.endswith("/")
        or "\\" in value
        or "\x00" in value
        or "\r" in value
        or "\n" in value
        or WINDOWS_DRIVE_RE.match(value)
    ):
        return False
    parts = value.split("/")
    return all(part and part not in (".", "..") for part in parts)


def is_valid_license_relpath(value):
    if not is_safe_relpath(value):
        return False
    return value in ("LICENSE", "NOTICE") or (value.startswith("licenses/") and len(value.split("/")) >= 2)


def validate_license_inventory(license_files):
    if not isinstance(license_files, dict) or not license_files:
        raise ValueError("Wheel receipt is missing trusted licenseFiles inventory")
    for rel, digest in license_files.items():
        if not is_valid_license_relpath(rel):
            raise ValueError(f"Unsafe or non-canonical receipt license path: {rel!r}")
        if not isinstance(digest, str) or not SHA256_RE.fullmatch(digest):
            raise ValueError(f"Invalid receipt license checksum for {rel}")
    if "LICENSE" not in license_files or "NOTICE" not in license_files:
        raise ValueError("Wheel receipt licenseFiles must include LICENSE and NOTICE")
    if not any(rel.startswith("licenses/") for rel in license_files):
        raise ValueError("Wheel receipt licenseFiles must include third-party notices under licenses/")
    return license_files


def _glob_matches_path(pattern, path):
    pat_parts = pattern.split("/")
    path_parts = path.split("/")
    if len(pat_parts) != len(path_parts):
        return False
    return all(
        len(pp) == len(tp) and all(pc == "?" or pc == tc for pc, tc in zip(pp, tp))
        for pp, tp in zip(pat_parts, path_parts)
    )


def license_glob_patterns(license_files):
    """Render valid, non-overlapping PyPA PEP 639 glob patterns for inventoried license files."""
    validate_license_inventory(license_files)
    raw_patterns = sorted({PYPA_GLOB_SAFE_RE.sub("?", name) for name in license_files})
    wildcard_patterns = [p for p in raw_patterns if "?" in p]
    patterns = [
        p
        for p in raw_patterns
        if "?" in p or not any(_glob_matches_path(wp, p) for wp in wildcard_patterns)
    ]
    for name in license_files:
        if sum(1 for p in patterns if _glob_matches_path(p, name)) != 1:
            raise ValueError(f"Ambiguous license glob pattern overlap for {name!r}")
    return patterns


def validate_core_metadata(meta):
    if meta.defects:
        raise ValueError(f"Wheel METADATA is malformed: {meta.defects[0]}")
    for header in frozenset(name.lower() for name in meta.keys()):
        if header not in RECOGNIZED_METADATA_FIELDS:
            raise ValueError(f"Wheel METADATA has unrecognized header: {header}")
        values = meta.get_all(header) or []
        if header in SINGLE_USE_METADATA_FIELDS and len(values) > 1:
            raise ValueError(f"Wheel METADATA has duplicate single-use header: {header}")
        if header == "project-url" and any("," not in value for value in values):
            raise ValueError("Wheel METADATA has invalid Project-URL header")
    payload = meta.get_payload()
    if meta.get_all("Description") is not None and isinstance(payload, str) and payload.strip():
        raise ValueError("Wheel METADATA must not provide both Description header and body")


def collect_license_files(inventory_rows):
    if not isinstance(inventory_rows, dict) or not inventory_rows:
        raise ValueError("Native inventory is missing")
    license_files = {
        name: digest
        for name, digest in sorted(inventory_rows.items())
        if name in ("LICENSE", "NOTICE") or name.startswith("licenses/")
    }
    validate_license_inventory(license_files)
    for name in license_files:
        if GLOB_META_RE.search(name):
            raise ValueError(f"License path contains unsupported glob metacharacter: {name!r}")
    return license_files


def third_party_license_paths(third_party):
    if not isinstance(third_party, dict):
        raise ValueError("Wheel THIRD-PARTY.json must be an object")
    referenced = []
    for field, expected in (
        ("rustStandardLibrary", EXPECTED_RUST_STDLIB_NOTICE),
        ("nativeRegexp", EXPECTED_NATIVE_REGEXP_NOTICE),
    ):
        rel = third_party.get(field)
        if rel != expected:
            raise ValueError(f"Wheel THIRD-PARTY.json has invalid {field} path")
        referenced.append(rel)
    packages = third_party.get("packages")
    if not isinstance(packages, list) or not packages:
        raise ValueError("Wheel THIRD-PARTY.json must list third-party packages")
    for pkg in packages:
        if not isinstance(pkg, dict):
            raise ValueError("Wheel THIRD-PARTY.json package entry must be an object")
        name = pkg.get("name")
        pkg_version = pkg.get("version")
        notices = pkg.get("notices")
        if not is_safe_segment(name) or not is_safe_segment(pkg_version):
            raise ValueError("Wheel THIRD-PARTY.json package name/version is invalid")
        if not isinstance(notices, list) or not notices:
            raise ValueError(f"Wheel THIRD-PARTY.json package {name} has no notices")
        for notice in notices:
            if not is_safe_relpath(notice):
                raise ValueError(f"Wheel THIRD-PARTY.json package {name} has invalid notice path")
            referenced.append(f"licenses/{name}-{pkg_version}/{notice}")
    return referenced


def inventory(directory):
    directory = Path(directory)
    rows = {}
    for line in (directory / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        digest, name = line.split("  ", 1)
        if name in rows or not is_safe_relpath(name):
            raise ValueError("Unsafe or duplicate inventory path")
        rows[name] = digest
    actual = set()
    for path in directory.rglob("*"):
        if path.is_symlink():
            raise ValueError("Symbolic links are not allowed")
        if path.is_file() and path.name != "SHA256SUMS":
            actual.add(path.relative_to(directory).as_posix())
    if actual != set(rows):
        raise ValueError("Native inventory differs")
    for name, digest in rows.items():
        if sha(directory / name) != digest:
            raise ValueError("Native inventory checksum differs")
    return rows


def inspect_wheel(path, receipt, *, source_root=ROOT):
    """Verify the actual ZIP, metadata, native bytes, license integrity, and every RECORD member."""
    path = Path(path)
    version = python_version(receipt["productVersion"])
    tag = "py3-none-" + TAGS[receipt["platform"]]
    expected_name = f"prts_mcp-{version}-{tag}.whl"
    if path.name != expected_name or receipt["version"] != version or sha(path) != receipt["sha256"]:
        raise ValueError("Wheel identity/checksum differs")
    expected_license_files = validate_license_inventory(receipt.get("licenseFiles"))
    expected_third_party_sha = receipt.get("thirdPartySha256")
    if not isinstance(expected_third_party_sha, str) or not SHA256_RE.fullmatch(expected_third_party_sha):
        raise ValueError("Wheel receipt is missing valid thirdPartySha256")
    with zipfile.ZipFile(path) as wheel:
        names = wheel.namelist()
        if len(names) != len(set(names)) or any(not is_safe_relpath(n) for n in names):
            raise ValueError("Unsafe wheel paths")
        dist = f"prts_mcp-{version}.dist-info"
        license_prefix = dist + "/licenses/"
        allowed = ("prts_mcp/", dist + "/")
        if any(not n.startswith(allowed) for n in names):
            raise ValueError("Unexpected wheel payload")
        native = "prts_mcp/_native/prts-mcp-ghcr" + (".exe" if receipt["platform"] == "windows-x64" else "")
        management = "prts_mcp/_native/prtsctl" + (".exe" if receipt["platform"] == "windows-x64" else "")
        if sorted(n for n in names if n.startswith("prts_mcp/_native/")) != sorted([native, management]):
            raise ValueError("Wheel must contain the server and management executables")
        expected_payload = {"prts_mcp/" + n for n in ("__init__.py", "server.py", "BUILD.json", "ABI.json", "THIRD-PARTY.json", "NATIVE.json")} | {native, management}
        if {n for n in names if n.startswith("prts_mcp/")} != expected_payload:
            raise ValueError("Unexpected package payload, including bundled data")
        expected_dist_files = {dist + "/" + n for n in ("METADATA", "WHEEL", "RECORD", "entry_points.txt")}
        actual_dist_files = {n for n in names if n.startswith(dist + "/") and not n.startswith(license_prefix)}
        if actual_dist_files != expected_dist_files:
            raise ValueError("Unexpected dist-info payload")
        for executable, key in ((native, "nativeSha256"), (management, "managementSha256")):
            digest = hashlib.sha256(wheel.read(executable)).hexdigest()
            if digest != receipt[key]:
                raise ValueError("Native executable changed")
            if receipt["platform"] != "windows-x64" and not (wheel.getinfo(executable).external_attr >> 16) & 0o111:
                raise ValueError("Native executable lost its executable bit")
        entrypoints = wheel.read(dist + "/entry_points.txt").decode("utf-8")
        if "prtsctl = prts_mcp.server:management_main" not in entrypoints or "prts-mcp = prts_mcp.server:main" not in entrypoints:
            raise ValueError("Wheel entry points differ")
        meta = Parser().parsestr(wheel.read(dist + "/METADATA").decode("utf-8"))
        validate_core_metadata(meta)
        if meta.get_all("Metadata-Version") != [EXPECTED_METADATA_VERSION]:
            raise ValueError("Wheel Metadata-Version differs")
        if (meta.get_all("Name") != ["prts-mcp"] or meta.get_all("Version") != [version]
                or meta.get_all("Requires-Python") != [">=3.11"] or meta.get_all("Requires-Dist")):
            raise ValueError("Wheel dependency/version metadata differs")
        if meta.get_all("License") is not None:
            raise ValueError("Wheel METADATA must not include legacy License header")
        if meta.get_all("License-Expression") != [EXPECTED_LICENSE_EXPRESSION]:
            raise ValueError("Wheel License-Expression differs")
        declared_license_files = meta.get_all("License-File")
        if not declared_license_files:
            raise ValueError("Wheel METADATA is missing License-File headers")
        if len(declared_license_files) != len(set(declared_license_files)):
            raise ValueError("Wheel METADATA has duplicate License-File headers")
        for rel in declared_license_files:
            if not is_valid_license_relpath(rel):
                raise ValueError(f"Unsafe or non-canonical License-File header: {rel!r}")
        if set(declared_license_files) != set(expected_license_files):
            raise ValueError("Wheel License-File headers do not match expected license inventory")
        wheel_meta = wheel.read(dist + "/WHEEL")
        if f"Tag: {tag}" not in wheel_meta.decode("utf-8") or b"Root-Is-Purelib: false" not in wheel_meta:
            raise ValueError("Wheel platform metadata differs")
        build = json.loads(wheel.read("prts_mcp/BUILD.json"))
        native_receipt = json.loads(wheel.read("prts_mcp/NATIVE.json"))
        for key in ("nativeSha256", "managementSha256"):
            if native_receipt.get(key) != receipt[key]:
                raise ValueError("Wheel native receipt differs")
        for key in ("commit", "platform"):
            if build[key] != receipt[key] or native_receipt[key] != receipt[key]:
                raise ValueError("Wheel provenance differs")
        if build["dirty"] or build["version"] != receipt["productVersion"] or native_receipt["version"] != version:
            raise ValueError("Wheel build version differs")
        actual_license_members = {n for n in names if n.startswith(license_prefix)}
        expected_license_members = {license_prefix + rel for rel in expected_license_files}
        if actual_license_members != expected_license_members:
            raise ValueError("Wheel license files do not match expected license inventory")
        source_root = Path(source_root)
        for root_notice in ("LICENSE", "NOTICE"):
            source_file = source_root / root_notice
            if not source_file.is_file():
                raise ValueError(f"Trusted source {root_notice} is missing")
            if wheel.read(license_prefix + root_notice) != source_file.read_bytes():
                raise ValueError(f"Wheel {root_notice} bytes differ from repository {root_notice}")
        for rel, expected_digest in expected_license_files.items():
            data = wheel.read(license_prefix + rel)
            try:
                data.decode("utf-8")
            except UnicodeDecodeError as error:
                raise ValueError(f"Wheel license file is not valid UTF-8: {rel}") from error
            actual_digest = hashlib.sha256(data).hexdigest()
            if actual_digest != expected_digest:
                raise ValueError(f"Wheel license file checksum differs: {rel}")
        third_party_bytes = wheel.read("prts_mcp/THIRD-PARTY.json")
        if hashlib.sha256(third_party_bytes).hexdigest() != expected_third_party_sha:
            raise ValueError("Wheel THIRD-PARTY.json checksum differs")
        third_party = json.loads(third_party_bytes)
        for rel in third_party_license_paths(third_party):
            if license_prefix + rel not in actual_license_members:
                raise ValueError(f"Wheel THIRD-PARTY.json references missing license file: {rel}")
        record = dist + "/RECORD"
        seen = set()
        for name, digest, size in csv.reader(io.StringIO(wheel.read(record).decode("utf-8"))):
            if name in seen:
                raise ValueError("Duplicate wheel RECORD entry")
            seen.add(name)
            if name == record:
                if digest or size:
                    raise ValueError("Invalid self RECORD")
                continue
            data = wheel.read(name)
            expected = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
            if digest != "sha256=" + expected or size != str(len(data)):
                raise ValueError("Wheel RECORD differs")
        if seen != set(names):
            raise ValueError("Wheel RECORD file set differs")
    return receipt
