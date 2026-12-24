from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from publish import missing_files, prepare, verify, candidate


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.receipts = [
            dict(
                filename=f"wheel-{i}.whl",
                version="3.2.2",
                sha256=str(i) * 64,
                thirdPartySha256="d" * 64,
                licenseFiles={
                    "LICENSE": "a" * 64,
                    "NOTICE": "b" * 64,
                    "licenses/native-regexp-NOTICES.txt": "c" * 64,
                },
            )
            for i in range(5)
        ]

    def remote(self, receipts):
        return dict(info=dict(version="3.2.2", requires_python=">=3.11", requires_dist=None), urls=[dict(filename=r["filename"], digests=dict(sha256=r["sha256"]), yanked=False) for r in receipts])

    def test_first_and_partial_upload_only_prepare_missing_files(self):
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            for r in self.receipts:
                (directory / r["filename"]).write_bytes(b"immutable fixture")
            output = directory / "upload"
            names = prepare(directory, self.receipts, None, output)
            self.assertEqual(len(names), 5)
            names = prepare(directory, self.receipts, self.remote(self.receipts[:2]), output)
            self.assertEqual(len(names), 3)
            self.assertEqual(sorted(p.name for p in output.iterdir()), names)
            self.assertEqual(missing_files(self.receipts, self.remote(self.receipts)), [])

    def test_conflicting_digest_yank_extra_file_and_metadata_fail_closed(self):
        for change in [lambda r: r['urls'][0]['digests'].update(sha256='bad'), lambda r: r['urls'][0].update(yanked=True), lambda r: r['urls'][0].update(filename='unexpected.whl'), lambda r: r['info'].update(requires_dist=['unexpected']), lambda r: r['info'].update(version='3.2.1')]:
            remote = self.remote(self.receipts)
            change(remote)
            with self.assertRaises(ValueError):
                missing_files(self.receipts, remote)

    def test_visibility_delay_partial_release_and_timeout(self):
        states = iter([None, self.remote(self.receipts[:3]), self.remote(self.receipts)])
        verify(self.receipts, fetch=lambda v: next(states), sleep=lambda n: None)
        with self.assertRaises(TimeoutError):
            verify(self.receipts, fetch=lambda v: None, timeout=0)

    def test_disabled_publisher_cannot_reach_tag_or_network_checks(self):
        import os
        from unittest.mock import patch
        with patch.dict(os.environ, {'RUST_PYPI_PUBLISH_ENABLED': 'false'}):
            with self.assertRaisesRegex(ValueError, 'disabled'):
                candidate()

    def test_downstream_completion_requires_success_when_pypi_enabled(self):
        import re
        from common import ROOT
        workflow = (ROOT / '.github/workflows/release-rust.yml').read_text()
        expression = workflow.split('  publish-non-npm:', 1)[1].split('if: >-', 1)[1].split('runs-on:', 1)[0].strip()
        for enabled in ['true', 'false', '']:
            for result in ['success', 'skipped', 'failure', 'cancelled']:
                values = {'github.ref_type': 'tag', 'vars.RUST_NON_NPM_PUBLISH_ENABLED': 'true',
                          'vars.RUST_PYPI_PUBLISH_ENABLED': enabled, 'needs.publish-pypi.result': result,
                          'needs.native.result': 'success', 'needs.cargo-source.result': 'success',
                          'needs.publish-crates.result': 'success', 'needs.publish-npm.result': 'success'}
                converted = expression.replace('always()', 'True')
                converted = re.sub(r'(?:github|vars|needs)\.[\w.-]+', lambda m: repr(values[m[0]]), converted)
                converted = converted.replace('&&', ' and ').replace('||', ' or ')
                actual = eval(' '.join(converted.split()), {'__builtins__': {}}, {})
                expected = result == 'success' or (enabled != 'true' and result == 'skipped')
                self.assertEqual(actual, expected, (enabled, result))

    def test_pypa_generated_action_is_ignored_but_source_changes_are_not(self):
        import subprocess
        from common import ROOT
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            subprocess.run(['git', 'init', '--quiet', str(root)], check=True)
            (root / '.gitignore').write_text((ROOT / '.gitignore').read_text())
            subprocess.run(['git', '-C', str(root), 'add', '.gitignore'], check=True)
            subprocess.run(['git', '-C', str(root), '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '--quiet', '-m', 'fixture'], check=True)
            generated = root / '.github/.tmp/.generated-actions/run-pypi-publish-in-docker-container/action.yml'
            generated.parent.mkdir(parents=True)
            generated.write_text('generated action')
            status = lambda: subprocess.check_output(['git', '-C', str(root), 'status', '--porcelain', '--untracked-files=normal'], text=True)
            self.assertEqual(status(), '')
            (root / '.github/unrelated.yml').write_text('unexpected source')
            self.assertIn('.github/', status())
            (root / '.gitignore').write_text('modified source')
            self.assertIn(' M .gitignore', status())

    def test_candidate_handoff_accepts_matching_snapshot_and_rejects_digest_mismatch(self):
        import json
        import os
        import shutil
        import subprocess
        from unittest.mock import patch
        import common
        from common import ROOT as REPO_ROOT, TAGS, sha, write
        import pack
        import publish
        from test_pack import build_native_fixture, mutate_wheel

        release_version = "3.3.1-rc.1"
        targets = json.loads((REPO_ROOT / "packaging/native/targets.json").read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for rel in (
                "LICENSE",
                "NOTICE",
                ".gitignore",
                "packaging/native/targets.json",
                "packaging/npm/data-release.json",
                "tools/npm/common.mjs",
                "tools/docker/inventory.mjs",
                "tools/release/common.mjs",
                "tools/release/check-version.mjs",
                "tools/release/verify-snapshot.mjs",
            ):
                dest = root / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(REPO_ROOT / rel, dest)
            (root / "Cargo.toml").write_text(f'[package]\nname = "prts-mcp"\nversion = "{release_version}"\n', encoding="utf-8")
            (root / "Cargo.lock").write_text(f'[[package]]\nname = "prts-mcp"\nversion = "{release_version}"\n', encoding="utf-8")
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            subprocess.run(["git", "-C", str(root), "add", "."], check=True)
            subprocess.run(
                ["git", "-C", str(root), "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "--quiet", "-m", "fixture"],
                check=True,
            )
            commit = subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()
            subprocess.run(["git", "-C", str(root), "tag", f"v{release_version}", commit], check=True)
            subprocess.run(["git", "-C", str(root), "update-ref", f"refs/remotes/origin/release/v{release_version}", commit], check=True)

            release_dir = root / "artifacts/release"
            release_dir.mkdir(parents=True)
            native = root / "artifacts/native-fixture"
            receipts_by_platform = {}
            for platform in TAGS:
                build_native_fixture(native, platform, targets, version=release_version, commit=commit)
                with (
                    patch.object(pack, "product_version", return_value=release_version),
                    patch.object(pack, "git", side_effect=lambda *args: "" if args[0] == "status" else commit),
                ):
                    receipt = pack.pack(platform, native, root / "artifacts/packed" / platform)
                wheel_src = root / "artifacts/packed" / platform / "wheels" / receipt["filename"]
                shutil.copy2(wheel_src, release_dir / receipt["filename"])
                write(release_dir / f"{platform}-pypi-package.json", receipt)
                write(release_dir / f"{platform}-pypi-evidence.json", {**receipt, "native": True})
                receipts_by_platform[platform] = receipt

            package_names = [
                *(f"@3akhp/prts-mcp-{p}" for p in targets),
                "@3akhp/prts-mcp-data",
                "@3akhp/prts-mcp-runtime",
                "prts-mcp",
                "prts-mcp-ts",
            ]
            write(
                release_dir / "RELEASE.json",
                {
                    "schema": "prts-mcp-release/v1",
                    "version": release_version,
                    "commit": commit,
                    "platforms": [{"platform": p} for p in targets],
                    "packages": [{"name": name, "version": release_version} for name in package_names],
                },
            )

            def write_snapshot_sums():
                (release_dir / "SHA256SUMS").write_text(
                    "".join(
                        f"{sha(p)}  {p.relative_to(release_dir).as_posix()}\n"
                        for p in sorted(release_dir.rglob("*"))
                        if p.is_file() and p.name != "SHA256SUMS"
                    ),
                    encoding="utf-8",
                )

            write_snapshot_sums()
            env = {
                "RUST_PYPI_PUBLISH_ENABLED": "true",
                "GITHUB_EVENT_NAME": "push",
                "GITHUB_REF_TYPE": "tag",
                "GITHUB_REF": f"refs/tags/v{release_version}",
                "GITHUB_REPOSITORY": "3aKHP/prts-mcp",
            }
            with patch.dict(os.environ, env), patch.object(publish, "ROOT", root), patch.object(common, "ROOT", root):
                # Exercises real git status, check-version.mjs --release, verify-snapshot.mjs, and inspect_wheel.
                directory, manifest, receipts = publish.candidate()
                self.assertEqual(directory, release_dir)
                self.assertEqual(manifest["commit"], commit)
                self.assertEqual(len(receipts), len(TAGS))

                # Unrecorded receipt edit is caught by real verify-snapshot.mjs checksum check
                linux_receipt = receipts_by_platform["linux-x64"]
                write(release_dir / "linux-x64-pypi-evidence.json", {**linux_receipt, "native": True, "thirdPartySha256": "0" * 64})
                with self.assertRaises(subprocess.CalledProcessError):
                    publish.candidate()

                # Same-path evidence licenseFiles digest mismatch (even with updated SHA256SUMS) fails closed
                bad_evidence = {
                    **linux_receipt,
                    "native": True,
                    "licenseFiles": {**linux_receipt["licenseFiles"], "licenses/native-regexp-NOTICES.txt": "0" * 64},
                }
                write(release_dir / "linux-x64-pypi-evidence.json", bad_evidence)
                write_snapshot_sums()
                with self.assertRaisesRegex(ValueError, "installation evidence differs"):
                    publish.candidate()
                write(release_dir / "linux-x64-pypi-evidence.json", {**linux_receipt, "native": True})

                # Same-path wheel notice bytes tampered (with recomputed RECORD, outer sha256, and SHA256SUMS)
                wheel_path = release_dir / linux_receipt["filename"]
                dist = f"prts_mcp-{linux_receipt['version']}.dist-info"
                tampered_wheel = root / "artifacts/tampered.whl"
                new_sha = mutate_wheel(
                    wheel_path,
                    tampered_wheel,
                    updates={dist + "/licenses/licenses/native-regexp-NOTICES.txt": b"tampered quickjs notice\n"},
                )
                shutil.copy2(tampered_wheel, wheel_path)
                updated_receipt = {**linux_receipt, "sha256": new_sha}
                write(release_dir / "linux-x64-pypi-package.json", updated_receipt)
                write(release_dir / "linux-x64-pypi-evidence.json", {**updated_receipt, "native": True})
                write_snapshot_sums()
                with self.assertRaisesRegex(ValueError, "license file checksum differs"):
                    publish.candidate()
