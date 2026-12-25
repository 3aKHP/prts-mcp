import base64
import csv
from email.parser import Parser
import hashlib
import io
import json
from pathlib import Path
import re
import shutil
import sys
import tempfile
import subprocess
import platform as host_platform
import venv
import zipfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from common import (
    EXPECTED_LICENSE_EXPRESSION,
    EXPECTED_METADATA_VERSION,
    ROOT,
    TAGS,
    inspect_wheel,
    product_version,
    python_version,
    sha,
    write,
)
import pack


def build_native_fixture(native, platform, targets, *, executable_text=None, version=None, commit="abc", extra_licenses=None):
    native.mkdir(parents=True, exist_ok=True)
    (native / "bin").mkdir(exist_ok=True)
    for path in (native / "bin").iterdir():
        path.unlink()
    shutil.copy2(ROOT / "LICENSE", native / "LICENSE")
    shutil.copy2(ROOT / "NOTICE", native / "NOTICE")
    license_entries = {
        "licenses/native-regexp-NOTICES.txt": "QuickJS upstream notice\n",
        "licenses/test-1.0.0/LICENSE": "MIT upstream crate notice\n",
        "licenses/rust-standard-library/COPYRIGHT-library.html": "<html>Rust stdlib copyright</html>\n",
        "licenses/rust-standard-library/licenses/MIT.txt": "Rust stdlib MIT notice\n",
    }
    if extra_licenses:
        license_entries.update(extra_licenses)
    for rel, body in license_entries.items():
        target_path = native / rel
        target_path.parent.mkdir(parents=True, exist_ok=True)
        target_path.write_text(body, encoding="utf-8")
    write(
        native / "THIRD-PARTY.json",
        {
            "scope": "locked normal/build dependency closure; upstream notices retained; build dependencies may not be linked",
            "rustStandardLibrary": "licenses/rust-standard-library/COPYRIGHT-library.html",
            "nativeRegexp": "licenses/native-regexp-NOTICES.txt",
            "packages": [
                {
                    "name": "test",
                    "version": "1.0.0",
                    "license": "MIT",
                    "notices": ["LICENSE"],
                }
            ],
        },
    )
    executable = native / "bin" / ("prts-mcp-ghcr.exe" if platform == "windows-x64" else "prts-mcp-ghcr")
    if executable_text is not None:
        executable.write_text(executable_text, encoding="utf-8")
    else:
        executable.write_bytes(b"synthetic native fixture")
    shutil.copy2(executable, native / "bin" / ("prtsctl.exe" if platform == "windows-x64" else "prtsctl"))
    write(native / "BUILD.json", dict(version=version or product_version(), commit=commit, platform=platform, target=targets[platform]["target"], dirty=False))
    write(native / "ABI.json", dict(platform=targets[platform]["target"]))
    (native / "SHA256SUMS").write_text(
        "".join(
            f"{sha(p)}  {p.relative_to(native).as_posix()}\n"
            for p in sorted(native.rglob("*"))
            if p.is_file() and p.name != "SHA256SUMS"
        ),
        encoding="utf-8",
    )


def mutate_wheel(source_wheel, dest_wheel, *, updates=None, removals=None, additions=None):
    """Clone a wheel with targeted member mutations and a recomputed valid RECORD."""
    updates = updates or {}
    removals = set(removals or ())
    additions = additions or {}
    dest_wheel.parent.mkdir(parents=True, exist_ok=True)
    record_name = None
    record_rows = []
    with zipfile.ZipFile(source_wheel) as source, zipfile.ZipFile(dest_wheel, "w") as target:
        for info in source.infolist():
            name = info.filename
            if name.endswith(".dist-info/RECORD"):
                record_name = name
                continue
            if name in removals:
                continue
            data = updates[name] if name in updates else source.read(name)
            target.writestr(info, data)
            digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
            record_rows.append((name, "sha256=" + digest, str(len(data))))
        for name, data in additions.items():
            target.writestr(name, data)
            digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
            record_rows.append((name, "sha256=" + digest, str(len(data))))
        assert record_name is not None
        record_rows.append((record_name, "", ""))
        buf = io.StringIO()
        csv.writer(buf, lineterminator="\n").writerows(record_rows)
        target.writestr(record_name, buf.getvalue().encode("utf-8"))
    return sha(dest_wheel)


class PackTests(unittest.TestCase):
    def test_versions(self):
        for product, expected in [("3.2.2", "3.2.2"), ("3.2.2-dev.0", "3.2.2.dev0"), ("3.2.2-alpha.1", "3.2.2a1"), ("3.2.2-beta.2", "3.2.2b2"), ("3.2.2-rc.1", "3.2.2rc1")]:
            self.assertEqual(python_version(product), expected)
        with self.assertRaises(ValueError):
            python_version("3.2.2-invalid.0")

    def test_all_platform_wheels_and_checksums(self):
        machine = host_platform.machine().lower()
        host_id = {'x86_64': 'linux-x64', 'amd64': 'linux-x64', 'aarch64': 'linux-arm64', 'arm64': 'linux-arm64'}.get(machine)
        libc, libc_version = host_platform.libc_ver()
        can_install = sys.platform == 'linux' and libc == 'glibc' and tuple(map(int, libc_version.split('.')[:2])) >= (2, 28)
        targets = json.loads((ROOT / "packaging/native/targets.json").read_text(encoding="utf-8"))
        expected_license_paths = sorted([
            "LICENSE",
            "NOTICE",
            "licenses/native-regexp-NOTICES.txt",
            "licenses/test-1.0.0/LICENSE",
            "licenses/rust-standard-library/COPYRIGHT-library.html",
            "licenses/rust-standard-library/licenses/MIT.txt",
        ])
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            native = directory / "native"
            for platform in TAGS:
                executable_text = f'#!{sys.executable}\nimport sys\nprint(sys.argv[1:])\n' if (can_install and platform == host_id) else None
                build_native_fixture(native, platform, targets, executable_text=executable_text)
                with patch.object(pack, "git", side_effect=lambda *args: "" if args[0] == "status" else "abc"):
                    receipt = pack.pack(platform, native, directory / platform)
                self.assertEqual(sorted(receipt["licenseFiles"]), expected_license_paths)
                for rel in expected_license_paths:
                    self.assertEqual(receipt["licenseFiles"][rel], sha(native / rel))
                wheel = directory / platform / "wheels" / receipt["filename"]
                inspect_wheel(wheel, receipt)
                subprocess.run(
                    [sys.executable, str(ROOT / "tools/pypi/check_wheel.py"), str(wheel), str(directory / platform / "package.json")],
                    check=True,
                )
                dist = f"prts_mcp-{receipt['version']}.dist-info"
                with zipfile.ZipFile(wheel) as archive:
                    meta = Parser().parsestr(archive.read(dist + "/METADATA").decode("utf-8"))
                    self.assertEqual(meta.get_all("Metadata-Version"), [EXPECTED_METADATA_VERSION])
                    self.assertEqual(meta.get_all("License-Expression"), [EXPECTED_LICENSE_EXPRESSION])
                    self.assertIsNone(meta.get_all("License"))
                    self.assertEqual(meta.get_all("License-File"), expected_license_paths)
                    for rel in expected_license_paths:
                        self.assertEqual(archive.read(f"{dist}/licenses/{rel}"), (native / rel).read_bytes())
                if can_install and platform == host_id:
                    environment = directory / 'installed'
                    venv.EnvBuilder(with_pip=True).create(environment)
                    interpreter = environment / 'bin/python'
                    subprocess.run([str(interpreter), '-m', 'pip', 'install', '--no-index', '--no-deps', str(wheel)], check=True, capture_output=True)
                    for command in [[str(environment / 'bin/prts-mcp')], [str(environment / 'bin/prtsctl')], [str(interpreter), '-m', 'prts_mcp.server']]:
                        result = subprocess.run(command + ['--version', '中文 空格'], capture_output=True, text=True, check=True)
                        self.assertEqual(result.stdout.strip(), "['--version', '中文 空格']")
                for key in ("nativeSha256", "managementSha256"):
                    with self.assertRaisesRegex(ValueError, "Native executable changed"):
                        inspect_wheel(wheel, dict(receipt, **{key: "0" * 64}))
                malformed = directory / platform / "missing-entry" / wheel.name
                digest = mutate_wheel(
                    wheel,
                    malformed,
                    updates={dist + "/entry_points.txt": b"[console_scripts]\nprts-mcp = prts_mcp.server:main\n"},
                )
                with self.assertRaisesRegex(ValueError, "entry points"):
                    inspect_wheel(malformed, dict(receipt, sha256=digest))
                bad = dict(receipt, sha256="0" * 64)
                with self.assertRaisesRegex(ValueError, "identity/checksum"):
                    inspect_wheel(wheel, bad)
                with patch.object(pack, "git", side_effect=lambda *args: "" if args[0] == "status" else "other"):
                    with self.assertRaisesRegex(ValueError, "same-commit"):
                        pack.pack(platform, native, directory / "bad")

    def test_license_metadata_and_integrity_negative_cases(self):
        targets = json.loads((ROOT / "packaging/native/targets.json").read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            native = directory / "native"
            build_native_fixture(native, "linux-x64", targets)
            with patch.object(pack, "git", side_effect=lambda *args: "" if args[0] == "status" else "abc"):
                receipt = pack.pack("linux-x64", native, directory / "out")
            wheel = directory / "out/wheels" / receipt["filename"]
            dist = f"prts_mcp-{receipt['version']}.dist-info"
            with zipfile.ZipFile(wheel) as archive:
                original_meta = archive.read(dist + "/METADATA").decode("utf-8")
                original_third_party = json.loads(archive.read("prts_mcp/THIRD-PARTY.json"))

            def check_mutated(case_name, pattern, *, updates=None, removals=None, additions=None, receipt_overrides=None):
                mutated = directory / "cases" / case_name / wheel.name
                digest = mutate_wheel(wheel, mutated, updates=updates, removals=removals, additions=additions)
                mutated_receipt = dict(receipt, sha256=digest)
                if receipt_overrides:
                    mutated_receipt.update(receipt_overrides)
                with self.assertRaisesRegex(ValueError, pattern, msg=case_name):
                    inspect_wheel(mutated, mutated_receipt)

            # Malformed METADATA (parser defect such as MissingHeaderBodySeparatorDefect)
            header_block, body_block = original_meta.split("\n\n", 1)
            malformed_meta = header_block + "\nmalformed-line-without-colon\n\n" + body_block
            check_mutated(
                "malformed-metadata-defect",
                "METADATA is malformed",
                updates={dist + "/METADATA": malformed_meta.encode("utf-8")},
            )
            # Duplicate single-use Core Metadata header (e.g. Summary)
            check_mutated(
                "duplicate-single-use-summary",
                "duplicate single-use header: summary",
                updates={
                    dist + "/METADATA": original_meta.replace(
                        "Summary: Arknights fan-creation MCP server with native Rust runtime\n",
                        "Summary: Arknights fan-creation MCP server with native Rust runtime\nSummary: Duplicate summary\n",
                        1,
                    ).encode("utf-8")
                },
            )
            # Wrong Metadata-Version
            check_mutated(
                "wrong-metadata-version",
                "Metadata-Version",
                updates={dist + "/METADATA": original_meta.replace("Metadata-Version: 2.5\n", "Metadata-Version: 2.4\n", 1).encode("utf-8")},
            )
            # Wrong License-Expression
            check_mutated(
                "wrong-license-expression",
                "License-Expression",
                updates={dist + "/METADATA": original_meta.replace("License-Expression: LicenseRef-MITNC-1.0\n", "License-Expression: MIT\n", 1).encode("utf-8")},
            )
            # Duplicate License-Expression
            check_mutated(
                "duplicate-license-expression",
                "duplicate single-use header: license-expression",
                updates={
                    dist + "/METADATA": original_meta.replace(
                        "License-Expression: LicenseRef-MITNC-1.0\n",
                        "License-Expression: LicenseRef-MITNC-1.0\nLicense-Expression: LicenseRef-MITNC-1.0\n",
                        1,
                    ).encode("utf-8")
                },
            )
            # Conflicting legacy License header (non-empty and empty)
            check_mutated(
                "legacy-license-nonempty",
                "legacy License",
                updates={
                    dist + "/METADATA": original_meta.replace(
                        "License-Expression: LicenseRef-MITNC-1.0\n",
                        "License-Expression: LicenseRef-MITNC-1.0\nLicense: MIT\n",
                        1,
                    ).encode("utf-8")
                },
            )
            check_mutated(
                "legacy-license-empty",
                "legacy License",
                updates={
                    dist + "/METADATA": original_meta.replace(
                        "License-Expression: LicenseRef-MITNC-1.0\n",
                        "License-Expression: LicenseRef-MITNC-1.0\nLicense:\n",
                        1,
                    ).encode("utf-8")
                },
            )
            # Missing License-File: LICENSE
            check_mutated(
                "missing-license-file-header",
                "License-File headers do not match",
                updates={dist + "/METADATA": original_meta.replace("License-File: LICENSE\n", "", 1).encode("utf-8")},
            )
            # Duplicate License-File header
            check_mutated(
                "duplicate-license-file-header",
                "duplicate License-File",
                updates={dist + "/METADATA": original_meta.replace("License-File: LICENSE\n", "License-File: LICENSE\nLicense-File: LICENSE\n", 1).encode("utf-8")},
            )
            # Non-canonical License-File paths
            for label, bad_path in [
                ("traversal", "licenses/../LICENSE"),
                ("backslash", "licenses\\test-1.0.0\\LICENSE"),
                ("absolute", "/LICENSE"),
                ("dot-segment", "./NOTICE"),
            ]:
                check_mutated(
                    f"non-canonical-{label}",
                    "Unsafe or non-canonical License-File",
                    updates={dist + "/METADATA": original_meta.replace("License-File: LICENSE\n", f"License-File: {bad_path}\n", 1).encode("utf-8")},
                )
            # Tampered LICENSE bytes (both with original receipt and forged receipt licenseFiles)
            tampered_license = b"MIT License (tampered)\n"
            check_mutated(
                "tampered-license-bytes",
                "Wheel LICENSE bytes differ",
                updates={dist + "/licenses/LICENSE": tampered_license},
            )
            forged_license_map = dict(receipt["licenseFiles"])
            forged_license_map["LICENSE"] = hashlib.sha256(tampered_license).hexdigest()
            check_mutated(
                "tampered-license-bytes-forged-receipt",
                "Wheel LICENSE bytes differ",
                updates={dist + "/licenses/LICENSE": tampered_license},
                receipt_overrides={"licenseFiles": forged_license_map},
            )
            # Tampered NOTICE bytes (both with original receipt and forged receipt licenseFiles)
            tampered_notice = b"Tampered notice\n"
            check_mutated(
                "tampered-notice-bytes",
                "Wheel NOTICE bytes differ",
                updates={dist + "/licenses/NOTICE": tampered_notice},
            )
            forged_notice_map = dict(receipt["licenseFiles"])
            forged_notice_map["NOTICE"] = hashlib.sha256(tampered_notice).hexdigest()
            check_mutated(
                "tampered-notice-bytes-forged-receipt",
                "Wheel NOTICE bytes differ",
                updates={dist + "/licenses/NOTICE": tampered_notice},
                receipt_overrides={"licenseFiles": forged_notice_map},
            )
            # Tampered third-party license file bytes
            check_mutated(
                "tampered-third-party-bytes",
                "Wheel license file checksum differs",
                updates={dist + "/licenses/licenses/rust-standard-library/licenses/MIT.txt": b"tampered third-party text\n"},
            )
            # Non-UTF-8 license file bytes rejected even when digests match RECORD and receipt
            non_utf8_bytes = b"\xff\xfeinvalid-utf8-notice\n"
            non_utf8_map = dict(receipt["licenseFiles"])
            non_utf8_map["licenses/rust-standard-library/licenses/MIT.txt"] = hashlib.sha256(non_utf8_bytes).hexdigest()
            check_mutated(
                "non-utf8-third-party-bytes",
                "not valid UTF-8",
                updates={dist + "/licenses/licenses/rust-standard-library/licenses/MIT.txt": non_utf8_bytes},
                receipt_overrides={"licenseFiles": non_utf8_map},
            )
            # Forged NOTICE path (nested fake NOTICE replacing root NOTICE)
            forged_notice_meta = original_meta.replace("License-File: NOTICE\n", "License-File: licenses/fake/NOTICE\n", 1).encode("utf-8")
            check_mutated(
                "forged-notice-path",
                "License-File headers do not match",
                updates={dist + "/METADATA": forged_notice_meta},
                removals={dist + "/licenses/NOTICE"},
                additions={dist + "/licenses/licenses/fake/NOTICE": (ROOT / "NOTICE").read_bytes()},
            )
            forged_no_root_notice = {k: v for k, v in receipt["licenseFiles"].items() if k != "NOTICE"}
            forged_no_root_notice["licenses/fake/NOTICE"] = receipt["licenseFiles"]["NOTICE"]
            check_mutated(
                "forged-notice-path-forged-receipt",
                "must include LICENSE and NOTICE",
                updates={dist + "/METADATA": forged_notice_meta},
                removals={dist + "/licenses/NOTICE"},
                additions={dist + "/licenses/licenses/fake/NOTICE": (ROOT / "NOTICE").read_bytes()},
                receipt_overrides={"licenseFiles": forged_no_root_notice},
            )
            # Simultaneously deleting third-party file AND its License-File declaration (top-level and deep)
            for label, rel in [
                ("top-level-quickjs", "licenses/native-regexp-NOTICES.txt"),
                ("deep-rust-stdlib", "licenses/rust-standard-library/licenses/MIT.txt"),
            ]:
                check_mutated(
                    f"drop-file-and-header-{label}",
                    "License-File headers do not match",
                    updates={dist + "/METADATA": original_meta.replace(f"License-File: {rel}\n", "", 1).encode("utf-8")},
                    removals={dist + "/licenses/" + rel},
                )
                # Omitting file from ZIP while keeping License-File header
                check_mutated(
                    f"drop-file-only-{label}",
                    "Wheel license files do not match",
                    removals={dist + "/licenses/" + rel},
                )
            # THIRD-PARTY.json dangling references (all other layers kept consistent!)
            for label, rel in [
                ("dangling-native-regexp", "licenses/native-regexp-NOTICES.txt"),
                ("dangling-rust-stdlib", "licenses/rust-standard-library/COPYRIGHT-library.html"),
                ("dangling-crate-notice", "licenses/test-1.0.0/LICENSE"),
            ]:
                reduced_map = {k: v for k, v in receipt["licenseFiles"].items() if k != rel}
                check_mutated(
                    label,
                    "THIRD-PARTY.json references missing license file",
                    updates={dist + "/METADATA": original_meta.replace(f"License-File: {rel}\n", "", 1).encode("utf-8")},
                    removals={dist + "/licenses/" + rel},
                    receipt_overrides={"licenseFiles": reduced_map},
                )
            # THIRD-PARTY.json pointing to non-existent file without removing anything
            broken_tp = json.loads(json.dumps(original_third_party))
            broken_tp["packages"][0]["notices"].append("MISSING-NOTICE")
            broken_tp_bytes = (json.dumps(broken_tp, indent=2) + "\n").encode("utf-8")
            check_mutated(
                "dangling-extra-third-party-ref",
                "THIRD-PARTY.json references missing license file",
                updates={"prts_mcp/THIRD-PARTY.json": broken_tp_bytes},
                receipt_overrides={"thirdPartySha256": hashlib.sha256(broken_tp_bytes).hexdigest()},
            )
            # THIRD-PARTY.json misattribution between QuickJS and Rust stdlib notices
            for field, swapped in (
                ("nativeRegexp", "licenses/rust-standard-library/COPYRIGHT-library.html"),
                ("rustStandardLibrary", "licenses/native-regexp-NOTICES.txt"),
            ):
                swapped_tp = json.loads(json.dumps(original_third_party))
                swapped_tp[field] = swapped
                swapped_tp_bytes = (json.dumps(swapped_tp, indent=2) + "\n").encode("utf-8")
                check_mutated(
                    f"misattributed-{field}",
                    f"THIRD-PARTY\\.json has invalid {field} path",
                    updates={"prts_mcp/THIRD-PARTY.json": swapped_tp_bytes},
                    receipt_overrides={"thirdPartySha256": hashlib.sha256(swapped_tp_bytes).hexdigest()},
                )
            # THIRD-PARTY.json checksum mismatch against receipt thirdPartySha256
            altered_tp = json.loads(json.dumps(original_third_party))
            altered_tp["scope"] = "altered scope"
            check_mutated(
                "third-party-digest-mismatch",
                "THIRD-PARTY\\.json checksum differs",
                updates={"prts_mcp/THIRD-PARTY.json": (json.dumps(altered_tp, indent=2) + "\n").encode("utf-8")},
            )
            # Missing trusted receipt thirdPartySha256
            missing_tp_sha_receipt = {k: v for k, v in receipt.items() if k != "thirdPartySha256"}
            with self.assertRaisesRegex(ValueError, "missing valid thirdPartySha256"):
                inspect_wheel(wheel, missing_tp_sha_receipt)
            # Missing trusted receipt licenseFiles (fail-closed, never silently skip)
            missing_receipt = {k: v for k, v in receipt.items() if k != "licenseFiles"}
            with self.assertRaisesRegex(ValueError, "missing trusted licenseFiles"):
                inspect_wheel(wheel, missing_receipt)
            # Missing trusted source LICENSE / NOTICE (fail-closed)
            empty_source_root = directory / "empty-source-root"
            empty_source_root.mkdir()
            with self.assertRaisesRegex(ValueError, "Trusted source LICENSE is missing"):
                inspect_wheel(wheel, receipt, source_root=empty_source_root)
            shutil.copy2(ROOT / "LICENSE", empty_source_root / "LICENSE")
            with self.assertRaisesRegex(ValueError, "Trusted source NOTICE is missing"):
                inspect_wheel(wheel, receipt, source_root=empty_source_root)
            # pack() rejects glob metacharacters in license paths
            bad_native = directory / "bad-glob-native"
            build_native_fixture(bad_native, "linux-x64", targets)
            bad_file = bad_native / "licenses/crate[1]/LICENSE"
            bad_file.parent.mkdir(parents=True)
            bad_file.write_text("notice\n", encoding="utf-8")
            (bad_native / "SHA256SUMS").write_text(
                "".join(
                    f"{sha(p)}  {p.relative_to(bad_native).as_posix()}\n"
                    for p in sorted(bad_native.rglob("*"))
                    if p.is_file() and p.name != "SHA256SUMS"
                ),
                encoding="utf-8",
            )
            with patch.object(pack, "git", side_effect=lambda *args: "" if args[0] == "status" else "abc"):
                with self.assertRaisesRegex(ValueError, "glob metacharacter"):
                    pack.pack("linux-x64", bad_native, directory / "bad-glob-out")

            # Locked crate build-metadata '+' path and non-BMP Unicode path emit valid PyPA PEP 639 globs
            # and resolve back to the exact original paths inside the built wheel.
            special_paths = {
                "licenses/toml_edit-0.25.17+spec-1.1.0/LICENSE-MIT": "toml_edit MIT notice\n",
                "licenses/unicode-1.0.0/LICENSE-\U00020000.txt": "non-BMP unicode notice\n",
            }
            special_native = directory / "special-paths-native"
            build_native_fixture(
                special_native,
                "linux-x64",
                targets,
                extra_licenses=special_paths,
            )
            special_out = directory / "special-paths-out"
            with patch.object(pack, "git", side_effect=lambda *args: "" if args[0] == "status" else "abc"):
                special_receipt = pack.pack("linux-x64", special_native, special_out)
            import tomllib
            rendered_pyproject = tomllib.loads((special_out / "stage/pyproject.toml").read_text(encoding="utf-8"))
            rendered_globs = rendered_pyproject["project"]["license-files"]
            self.assertIn("licenses/toml_edit-0.25.17?spec-1.1.0/LICENSE-MIT", rendered_globs)
            self.assertIn("licenses/unicode-1.0.0/LICENSE-?.txt", rendered_globs)
            for pattern in rendered_globs:
                self.assertRegex(pattern, r"^[A-Za-z0-9_./?-]+$")
            for rel in special_paths:
                self.assertIn(rel, special_receipt["licenseFiles"])
            special_wheel = special_out / "wheels" / special_receipt["filename"]
            inspect_wheel(special_wheel, special_receipt)
