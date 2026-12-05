#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Karakara Labs
#
# SPDX-License-Identifier: Apache-2.0

"""Authoritative unit and contract tests for `justfile` and extracted `scripts/*.sh`."""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
SCRIPTS_DIR = REPO_ROOT / "scripts"


def _make_executable(path: Path, content: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


@dataclass(frozen=True)
class HygieneViolationCase:
    name: str
    justfile_content: str
    extra_script: tuple[str, str, bool] | None
    expected_substring: str


@dataclass(frozen=True)
class RunAgentCase:
    name: str
    cli_args: tuple[str, ...]
    create_web_dist: bool
    dotenv_content: str
    env_overrides: tuple[tuple[str, str], ...]
    expected_serve_args: tuple[str, ...]
    expected_installed_agents: tuple[str, ...]


class JustfileAndScriptsTests(unittest.TestCase):
    """Validate `check-shell-hygiene.sh`, `run-agent.sh`, `otel-summary.sh`, and `check-host.sh`."""

    def test_repo_shell_hygiene_passes(self) -> None:
        res = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "check-shell-hygiene.sh")],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            res.returncode,
            0,
            msg=f"check-shell-hygiene.sh failed:\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}",
        )
        self.assertIn("Shell & justfile hygiene passed.", res.stdout)

    def test_shell_hygiene_rejects_violations_matrix(self) -> None:
        cases = (
            HygieneViolationCase(
                name="inlined_shebang",
                justfile_content="foo:\n    #!/usr/bin/env bash\n    echo hi\n",
                extra_script=None,
                expected_substring="inlined shebang recipe body",
            ),
            HygieneViolationCase(
                name="multiline_recipe",
                justfile_content="foo:\n    cargo fmt --all\n    cargo clippy\n",
                extra_script=None,
                expected_substring="multi-line recipe command",
            ),
            HygieneViolationCase(
                name="missing_script",
                justfile_content="foo:\n    ./scripts/does-not-exist.sh\n",
                extra_script=None,
                expected_substring="does not exist",
            ),
            HygieneViolationCase(
                name="non_executable_script",
                justfile_content="foo:\n    ./scripts/not-exec.sh\n",
                extra_script=("scripts/not-exec.sh", "#!/usr/bin/env bash\necho ok\n", False),
                expected_substring="is not executable",
            ),
            HygieneViolationCase(
                name="syntax_error_script",
                justfile_content="fmt:\n    cargo fmt --all\n",
                extra_script=("scripts/broken.sh", "#!/usr/bin/env bash\nif [[ 1 -eq 1\n", True),
                expected_substring="bash -n syntax error",
            ),
        )

        for case in cases:
            with self.subTest(case=case.name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "scripts").mkdir(parents=True, exist_ok=True)
                (root / "justfile").write_text(case.justfile_content, encoding="utf-8")
                if case.extra_script is not None:
                    rel_path, body, executable = case.extra_script
                    target = root / rel_path
                    if executable:
                        _make_executable(target, body)
                    else:
                        target.parent.mkdir(parents=True, exist_ok=True)
                        target.write_text(body, encoding="utf-8")
                        target.chmod(0o644)

                env = os.environ.copy()
                env["KARAKARA_ROOT_DIR"] = str(root)
                # Hide shellcheck in synthetic temp dirs so only the target violation is asserted.
                env["PATH"] = "/usr/bin:/bin"
                res = subprocess.run(
                    ["/bin/bash", str(SCRIPTS_DIR / "check-shell-hygiene.sh")],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertNotEqual(res.returncode, 0, msg=f"Expected failure for {case.name}")
                self.assertIn(case.expected_substring, res.stderr)

    def test_run_agent_execution_matrix(self) -> None:
        cases = (
            RunAgentCase(
                name="stdio_bare_without_web_dist",
                cli_args=("--stdio", "--web-if-present"),
                create_web_dist=False,
                dotenv_content="",
                env_overrides=(),
                expected_serve_args=(
                    "serve",
                    "--serve-http",
                    "127.0.0.1:18080",
                    "--repository-url",
                    "http://127.0.0.1:18080/repository",
                    "--state-dir",
                    ".runner-state",
                    "--repository-dir",
                    ".repository",
                    "--a2a-stdio",
                ),
                expected_installed_agents=(),
            ),
            RunAgentCase(
                name="stdio_bare_with_web_dist",
                cli_args=("--stdio", "--web-if-present"),
                create_web_dist=True,
                dotenv_content="",
                env_overrides=(),
                expected_serve_args=(
                    "serve",
                    "--serve-http",
                    "127.0.0.1:18080",
                    "--repository-url",
                    "http://127.0.0.1:18080/repository",
                    "--state-dir",
                    ".runner-state",
                    "--repository-dir",
                    ".repository",
                    "--a2a-stdio",
                    "--web-dir",
                    "web/dist",
                ),
                expected_installed_agents=(),
            ),
            RunAgentCase(
                name="stdio_provenance_single_agent",
                cli_args=("--stdio", "--provenance", "agents/clickup-agent"),
                create_web_dist=False,
                dotenv_content="",
                env_overrides=(),
                expected_serve_args=(
                    "serve",
                    "--serve-http",
                    "127.0.0.1:18080",
                    "--repository-url",
                    "http://127.0.0.1:18080/repository",
                    "--state-dir",
                    ".runner-state",
                    "--repository-dir",
                    ".repository",
                    "--provenance-db",
                    "provenance.db",
                    "--a2a-stdio",
                ),
                expected_installed_agents=("agents/clickup-agent",),
            ),
            RunAgentCase(
                name="http_multi_agent_dotenv_and_caller_override",
                cli_args=(
                    "--http",
                    "--provenance",
                    "--web",
                    "agents/coordinator-agent",
                    "agents/notion-agent",
                ),
                create_web_dist=False,
                dotenv_content="RUNNER_HTTP_BIND=127.0.0.1:11111\nPROVENANCE_DB=from-dotenv.db\n",
                env_overrides=(("RUNNER_HTTP_BIND", "127.0.0.1:19090"),),
                expected_serve_args=(
                    "serve",
                    "--serve-http",
                    "127.0.0.1:19090",
                    "--repository-url",
                    "http://127.0.0.1:19090/repository",
                    "--state-dir",
                    ".runner-state",
                    "--repository-dir",
                    ".repository",
                    "--provenance-db",
                    "from-dotenv.db",
                    "--web-dir",
                    "web/dist",
                ),
                expected_installed_agents=("agents/coordinator-agent", "agents/notion-agent"),
            ),
        )

        mock_karak_script = """#!/usr/bin/env python3
import json, os, pathlib, sys, time

log_path = pathlib.Path(os.environ["MOCK_LOG_FILE"])
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"bin": "karak", "args": sys.argv[1:]}) + "\\n")

if sys.argv[1:2] == ["serve"]:
    expected = int(os.environ.get("MOCK_EXPECT_INSTALLS", "0"))
    deadline = time.monotonic() + 3.0
    while expected > 0 and time.monotonic() < deadline:
        lines = [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines() if line]
        installs = [row for row in lines if row["bin"] == "karak" and row["args"][:2] == ["install", "agent"]]
        if len(installs) >= expected:
            break
        time.sleep(0.02)
"""
        mock_wait_script = """#!/usr/bin/env python3
import json, os, pathlib, sys

log_path = pathlib.Path(os.environ["MOCK_LOG_FILE"])
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"bin": "wait", "args": sys.argv[1:]}) + "\\n")
"""

        for case in cases:
            with self.subTest(case=case.name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                if case.create_web_dist:
                    (root / "web" / "dist").mkdir(parents=True, exist_ok=True)
                if case.dotenv_content:
                    (root / ".env").write_text(case.dotenv_content, encoding="utf-8")

                log_file = root / "invocations.jsonl"
                log_file.write_text("", encoding="utf-8")
                karak_bin = _make_executable(root / "bin" / "mock-karak", mock_karak_script)
                wait_bin = _make_executable(root / "bin" / "mock-wait", mock_wait_script)

                env = os.environ.copy()
                for k in (
                    "PROVENANCE_DB",
                    "RUNNER_HTTP_BIND",
                    "RUNNER_BASE_URL",
                    "REPOSITORY_URL",
                    "RUNNER_HTTP_READY_SECS",
                    "RUNNER_STATE_DIR",
                    "RUNNER_REPOSITORY_DIR",
                ):
                    env.pop(k, None)
                env["KARAKARA_ROOT_DIR"] = str(root)
                env["KARAK_BIN"] = str(karak_bin)
                env["WAIT_RUNNER_HTTP_BIN"] = str(wait_bin)
                env["MOCK_LOG_FILE"] = str(log_file)
                env["MOCK_EXPECT_INSTALLS"] = str(len(case.expected_installed_agents))
                for key, val in case.env_overrides:
                    env[key] = val

                res = subprocess.run(
                    ["bash", str(SCRIPTS_DIR / "run-agent.sh"), *case.cli_args],
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=False,
                )
                self.assertEqual(res.returncode, 0, msg=f"STDERR: {res.stderr}")

                records = [
                    json.loads(line)
                    for line in log_file.read_text(encoding="utf-8").splitlines()
                    if line.strip()
                ]
                serves = [r["args"] for r in records if r["bin"] == "karak" and r["args"][:1] == ["serve"]]
                self.assertEqual(serves, [list(case.expected_serve_args)])

                installs = [
                    r["args"]
                    for r in records
                    if r["bin"] == "karak" and r["args"][:2] == ["install", "agent"]
                ]
                installed_paths = tuple(args[args.index("--path") + 1] for args in installs)
                self.assertEqual(installed_paths, case.expected_installed_agents)

                waits = [r["args"] for r in records if r["bin"] == "wait"]
                self.assertEqual(len(waits), 1 if case.expected_installed_agents else 0)

    def test_run_agent_help_and_unknown_option(self) -> None:
        help_res = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "run-agent.sh"), "--help"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(help_res.returncode, 0)
        self.assertIn("Usage: scripts/run-agent.sh", help_res.stderr)

        bad_res = subprocess.run(
            ["bash", str(SCRIPTS_DIR / "run-agent.sh"), "--not-a-flag"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(bad_res.returncode, 2)
        self.assertIn("unknown option: --not-a-flag", bad_res.stderr)

    def test_otel_summary_renders_prometheus_metrics(self) -> None:
        if shutil.which("jq") is None:
            self.skipTest("jq is not installed on PATH")

        mock_curl = """#!/usr/bin/env python3
import json, sys

joined = " ".join(sys.argv[1:])
payload = {"status": "success", "data": {"resultType": "vector", "result": []}}

if "baml_rt_llm_call_duration_ms_sum" in joined and "sort_desc" not in joined and " / " not in joined:
    payload["data"]["result"] = [{"metric": {}, "value": [1700000000, "1500"]}]
elif "baml_rt_tool_invocation_duration_ms_sum" in joined and "sort_desc" not in joined:
    payload["data"]["result"] = [{"metric": {}, "value": [1700000000, "250"]}]
elif "context_projection_stage_duration_ms_sum" in joined:
    payload["data"]["result"] = [
        {"metric": {"service_instance_id": "run123456789", "stage": "hydrate_refs"}, "value": [1700000000, "4.2"]}
    ]
elif "count_over_time(baml_rt_quickjs_context_projection_stage_duration_ms_count" in joined:
    payload["data"]["result"] = [{"metric": {"service_instance_id": "run123456789"}, "value": [1700000000, "3"]}]
elif "baml_rt_tools_tool_vm_active" in joined:
    payload["data"]["result"] = [{"metric": {"trust_domain": "sandbox"}, "value": [1700000000, "2"]}]

print(json.dumps(payload))
"""
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir = Path(tmp) / "bin"
            _make_executable(bin_dir / "curl", mock_curl)
            env = os.environ.copy()
            env["PATH"] = f"{bin_dir}:{env.get('PATH', '')}"

            res = subprocess.run(
                ["bash", str(SCRIPTS_DIR / "otel-summary.sh"), "15m"],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, msg=f"STDERR: {res.stderr}")
            self.assertIn("== OTEL summary (window: 15m) ==", res.stdout)
            self.assertIn("LLM total:  1.50s", res.stdout)
            self.assertIn("Tool total: 250ms", res.stdout)
            self.assertIn("* run12345 hydrate_refs", res.stdout)
            self.assertIn("active sandbox", res.stdout)

    def test_check_host_typescript_major_version_matrix(self) -> None:
        for version_str, expect_ok in (("Version 5.8.2", False), ("Version 6.0.2", True)):
            with self.subTest(tsc=version_str), tempfile.TemporaryDirectory() as tmp:
                bin_dir = Path(tmp) / "bin"
                _make_executable(bin_dir / "uname", "#!/bin/sh\necho Darwin\n")
                _make_executable(bin_dir / "tsc", f"#!/bin/sh\necho '{version_str}'\n")
                env = os.environ.copy()
                env["PATH"] = f"{bin_dir}:/usr/bin:/bin"

                res = subprocess.run(
                    ["/bin/bash", str(SCRIPTS_DIR / "check-host.sh")],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if expect_ok:
                    self.assertEqual(res.returncode, 0, msg=res.stderr)
                    self.assertIn("Host deps OK:", res.stdout)
                else:
                    self.assertNotEqual(res.returncode, 0)
                    self.assertIn("typescript@6", res.stderr)

    def test_container_runtime_auto_detection_in_otel_and_tool_runtime_scripts(self) -> None:
        stub_engine = """#!/usr/bin/env python3
import json, os, pathlib, sys

name = pathlib.Path(sys.argv[0]).name
log_path = pathlib.Path(os.environ["MOCK_CONTAINER_LOG"])
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"bin": name, "args": sys.argv[1:]}) + "\\n")
if sys.argv[1:3] == ["image", "inspect"]:
    print("sha256:deadbeef1234")
"""
        stub_cargo = """#!/usr/bin/env python3
import json, os, pathlib, sys
log_path = pathlib.Path(os.environ["MOCK_CONTAINER_LOG"])
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps({"bin": "cargo", "args": sys.argv[1:]}) + "\\n")
"""
        for available_bins, expected_bin, expected_build_flag in (
            (("podman", "docker"), "podman", "--format"),
            (("docker",), "docker", "--provenance=false"),
        ):
            with self.subTest(bins=available_bins), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "operations" / "observability").mkdir(parents=True, exist_ok=True)
                bin_dir = root / "bin"
                bin_dir.mkdir(parents=True, exist_ok=True)
                for tool in ("bash", "dirname", "env", "python3"):
                    resolved = shutil.which(tool)
                    if resolved is not None:
                        (bin_dir / tool).symlink_to(resolved)
                for b in available_bins:
                    _make_executable(bin_dir / b, stub_engine)
                _make_executable(bin_dir / "cargo", stub_cargo)
                log_file = root / "container.jsonl"
                log_file.write_text("", encoding="utf-8")

                env = os.environ.copy()
                env.pop("CONTAINER_RUNTIME", None)
                env["KARAKARA_ROOT_DIR"] = str(root)
                env["MOCK_CONTAINER_LOG"] = str(log_file)
                env["PATH"] = str(bin_dir)

                otel_res = subprocess.run(
                    ["/bin/bash", str(SCRIPTS_DIR / "otel-stack.sh"), "up"],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(otel_res.returncode, 0, msg=otel_res.stderr)

                img_res = subprocess.run(
                    ["/bin/bash", str(SCRIPTS_DIR / "tool-runtime-image.sh")],
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(img_res.returncode, 0, msg=img_res.stderr)
                self.assertIn("sha256:deadbeef1234", img_res.stdout)

                calls = [
                    json.loads(line)
                    for line in log_file.read_text(encoding="utf-8").splitlines()
                    if line.strip()
                ]
                self.assertEqual(
                    calls[0],
                    {"bin": expected_bin, "args": ["compose", "up", "-d"]},
                )
                self.assertEqual(calls[1]["bin"], "cargo")
                self.assertEqual(calls[2]["bin"], expected_bin)
                self.assertIn(expected_build_flag, calls[2]["args"])


if __name__ == "__main__":
    unittest.main()
