#!/usr/bin/env python3
"""Stdlib-only JSON Schema and doc-contract validation tests for PeerParty."""

from __future__ import annotations

import contextlib
import io
import json
import pathlib
import re
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
TOOLS_DIR = str(ROOT / "tools")
if TOOLS_DIR not in sys.path:
    sys.path.insert(0, TOOLS_DIR)

import hygiene  # noqa: E402
import hygiene_check  # noqa: E402
import new_sdk  # noqa: E402
import verify  # noqa: E402
from hygiene import _make_violation  # noqa: E402

VALID_SCHEMA_TYPES = frozenset(
    {"object", "array", "string", "integer", "number", "boolean", "null"}
)
SUPPORTED_DRAFT = "https://json-schema.org/draft/2020-12/schema"


def _resolve_ref(ref: str, root_schema: dict[str, object]) -> dict[str, object]:
    if not ref.startswith("#/"):
        raise AssertionError(f"Unsupported external $ref: {ref}")
    cur: object = root_schema
    for part in ref[2:].split("/"):
        key = part.replace("~1", "/").replace("~0", "~")
        if not isinstance(cur, dict) or key not in cur:
            raise AssertionError(f"Unresolvable $ref: {ref}")
        cur = cur[key]
    if not isinstance(cur, dict):
        raise AssertionError(f"$ref target is not an object: {ref}")
    return cur


def _matches_type(value: object, expected_type: str) -> bool:
    if expected_type == "null":
        return value is None
    if expected_type == "boolean":
        return isinstance(value, bool)
    if expected_type == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if expected_type == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if expected_type == "string":
        return isinstance(value, str)
    if expected_type == "array":
        return isinstance(value, list)
    if expected_type == "object":
        return isinstance(value, dict)
    raise AssertionError(f"Unknown JSON Schema type: {expected_type!r}")


def validate_json_schema(
    instance: object,
    schema: dict[str, object],
    root_schema: dict[str, object] | None = None,
    path: str = "$",
) -> list[str]:
    """Validate `instance` against a JSON Schema 2020-12 subset using Python stdlib only."""
    if root_schema is None:
        root_schema = schema
    errors: list[str] = []

    if "$ref" in schema:
        target = _resolve_ref(str(schema["$ref"]), root_schema)
        errors.extend(validate_json_schema(instance, target, root_schema, path))

    if "oneOf" in schema:
        subs = schema["oneOf"]
        assert isinstance(subs, list)
        matches = sum(
            1 for sub in subs if not validate_json_schema(instance, sub, root_schema, path)
        )
        if matches != 1:
            errors.append(f"{path}: expected exactly 1 oneOf match, got {matches}")

    if "anyOf" in schema:
        subs = schema["anyOf"]
        assert isinstance(subs, list)
        if not any(not validate_json_schema(instance, sub, root_schema, path) for sub in subs):
            errors.append(f"{path}: matched none of anyOf branches")

    if "const" in schema and instance != schema["const"]:
        errors.append(f"{path}: expected const {schema['const']!r}, got {instance!r}")

    if "enum" in schema:
        allowed = schema["enum"]
        assert isinstance(allowed, list)
        if instance not in allowed:
            errors.append(f"{path}: {instance!r} not in enum {allowed!r}")

    if "type" in schema:
        raw_type = schema["type"]
        if isinstance(raw_type, str):
            allowed_types = [raw_type]
        else:
            assert isinstance(raw_type, list)
            allowed_types = raw_type
        if not any(_matches_type(instance, str(t)) for t in allowed_types):
            errors.append(
                f"{path}: expected type {raw_type!r}, got {type(instance).__name__} ({instance!r})"
            )
            return errors

    if isinstance(instance, str):
        if "minLength" in schema:
            min_len = schema["minLength"]
            assert isinstance(min_len, int)
            if len(instance) < min_len:
                errors.append(f"{path}: length {len(instance)} < minLength {min_len}")
        if "maxLength" in schema:
            max_len = schema["maxLength"]
            assert isinstance(max_len, int)
            if len(instance) > max_len:
                errors.append(f"{path}: length {len(instance)} > maxLength {max_len}")
        if "pattern" in schema and re.search(str(schema["pattern"]), instance) is None:
            errors.append(f"{path}: {instance!r} does not match pattern {schema['pattern']!r}")

    if isinstance(instance, (int, float)) and not isinstance(instance, bool):
        if "minimum" in schema and instance < float(schema["minimum"]):  # type: ignore[arg-type]
            errors.append(f"{path}: {instance!r} < minimum {schema['minimum']}")
        if "maximum" in schema and instance > float(schema["maximum"]):  # type: ignore[arg-type]
            errors.append(f"{path}: {instance!r} > maximum {schema['maximum']}")

    if isinstance(instance, list):
        if "minItems" in schema:
            min_items = schema["minItems"]
            assert isinstance(min_items, int)
            if len(instance) < min_items:
                errors.append(f"{path}: len {len(instance)} < minItems {min_items}")
        if "maxItems" in schema:
            max_items = schema["maxItems"]
            assert isinstance(max_items, int)
            if len(instance) > max_items:
                errors.append(f"{path}: len {len(instance)} > maxItems {max_items}")
        if "items" in schema and isinstance(schema["items"], dict):
            item_schema = schema["items"]
            for idx, item in enumerate(instance):
                errors.extend(
                    validate_json_schema(item, item_schema, root_schema, f"{path}[{idx}]")
                )

    if isinstance(instance, dict):
        required = schema.get("required", [])
        if isinstance(required, list):
            for key in required:
                if key not in instance:
                    errors.append(f"{path}: missing required key {key!r}")
        raw_props = schema.get("properties")
        props: dict[str, object] = raw_props if isinstance(raw_props, dict) else {}
        raw_pat_props = schema.get("patternProperties")
        pat_props: dict[str, object] = raw_pat_props if isinstance(raw_pat_props, dict) else {}
        additional = schema.get("additionalProperties", True)
        for k, v in instance.items():
            matched_schema = False
            prop_schema = props.get(k)
            if isinstance(prop_schema, dict):
                matched_schema = True
                errors.extend(validate_json_schema(v, prop_schema, root_schema, f"{path}.{k}"))
            for pat, sub in pat_props.items():
                if re.search(str(pat), k) and isinstance(sub, dict):
                    matched_schema = True
                    errors.extend(validate_json_schema(v, sub, root_schema, f"{path}.{k}"))
            if not matched_schema:
                if additional is False:
                    errors.append(f"{path}: unexpected additional property {k!r}")
                elif isinstance(additional, dict):
                    errors.extend(validate_json_schema(v, additional, root_schema, f"{path}.{k}"))

    return errors


def _audit_schema_node(node: object, root_schema: dict[str, object], path: str = "$") -> list[str]:
    """Check internal structural validity of a JSON Schema document."""
    errors: list[str] = []
    if not isinstance(node, dict):
        return [f"{path}: schema node must be an object"]
    if "$ref" in node:
        try:
            _resolve_ref(str(node["$ref"]), root_schema)
        except AssertionError as exc:
            errors.append(f"{path}: {exc}")
    if "type" in node:
        raw_t = node["type"]
        types = [raw_t] if isinstance(raw_t, str) else raw_t if isinstance(raw_t, list) else []
        if not types:
            errors.append(f"{path}: invalid type {raw_t!r}")
        for t in types:
            if t not in VALID_SCHEMA_TYPES:
                errors.append(f"{path}: unknown type {t!r}")
    if "pattern" in node:
        try:
            re.compile(str(node["pattern"]))
        except re.error as exc:
            errors.append(f"{path}: invalid regex pattern {node['pattern']!r}: {exc}")
    for key in ("properties", "$defs", "patternProperties"):
        sub = node.get(key)
        if isinstance(sub, dict):
            for k, v in sub.items():
                if key == "patternProperties":
                    try:
                        re.compile(str(k))
                    except re.error as exc:
                        errors.append(f"{path}.{key}.{k}: invalid regex: {exc}")
                errors.extend(_audit_schema_node(v, root_schema, f"{path}.{key}.{k}"))
    if isinstance(node.get("items"), dict):
        errors.extend(_audit_schema_node(node["items"], root_schema, f"{path}.items"))
    if isinstance(node.get("additionalProperties"), dict):
        errors.extend(
            _audit_schema_node(
                node["additionalProperties"], root_schema, f"{path}.additionalProperties"
            )
        )
    for key in ("oneOf", "anyOf", "allOf"):
        subs = node.get(key)
        if isinstance(subs, list):
            for idx, sub in enumerate(subs):
                errors.extend(_audit_schema_node(sub, root_schema, f"{path}.{key}[{idx}]"))
    return errors


def _extract_const_values(def_obj: dict[str, object], prop_name: str) -> set[str]:
    values: set[str] = set()
    one_of = def_obj.get("oneOf")
    if not isinstance(one_of, list):
        return values
    for branch in one_of:
        if not isinstance(branch, dict):
            continue
        props = branch.get("properties", {})
        if isinstance(props, dict) and isinstance(props.get(prop_name), dict):
            c = props[prop_name].get("const")
            if isinstance(c, str):
                values.add(c)
    return values


def _extract_rust_impl_wire_tags(text: str, type_name: str, field_name: str) -> set[str]:
    m = re.search(rf"impl\s+{re.escape(type_name)}\s*\{{", text)
    if not m:
        raise AssertionError(f"Could not find `impl {type_name}`")
    # Extract to_json body up to `from_json`.
    to_json_m = re.search(r"pub\s+fn\s+to_json\s*\(&self\)\s*->\s*Json\s*\{", text[m.start() :])
    if not to_json_m:
        raise AssertionError(f"Could not find `to_json` in `impl {type_name}`")
    start = m.start() + to_json_m.end()
    from_json_m = re.search(r"pub\s+fn\s+from_json\b", text[start:])
    body = text[start : start + from_json_m.start()] if from_json_m else text[start:]
    tags = set(re.findall(rf'"{re.escape(field_name)}"\s*=>\s*"([^"]+)"', body))
    tags.update(
        re.findall(
            rf'\(\s*"{re.escape(field_name)}"\.into\(\)\s*,\s*Json::str\("([^"]+)"\)\s*\)', body
        )
    )
    return tags


def _extract_markdown_section_tags(doc_text: str, heading: str) -> set[str]:
    m = re.search(rf"(?ms)^##\s+{re.escape(heading)}(?:\s|$)(.*?)(?=^## |\Z)", doc_text)
    if not m:
        raise AssertionError(f"Could not find heading `## {heading}`")
    tags: set[str] = set()
    for line in m.group(1).splitlines():
        stripped = line.strip()
        if not stripped.startswith("|") or stripped.startswith("| ---"):
            continue
        cells = [c.strip() for c in stripped.strip("|").split("|")]
        if len(cells) >= 2 and cells[0] != "Variant":
            tm = re.fullmatch(r"`([a-z0-9_]+)`", cells[1])
            if tm:
                tags.add(tm.group(1))
    return tags


class SchemaValidationTests(unittest.TestCase):
    def test_all_schemas_are_valid_draft_2020_12(self) -> None:
        schemas = sorted((ROOT / "docs" / "schemas").glob("*.schema.json"))
        self.assertEqual(
            [p.name for p in schemas],
            [
                "check-notices-json.schema.json",
                "check-vendor-retour-json.schema.json",
                "hygiene-json.schema.json",
                "ipc.schema.json",
                "libcurl-pattern.schema.json",
                "new-sdk-json.schema.json",
                "rallyhere-config.schema.json",
                "verify-json.schema.json",
            ],
        )
        for path in schemas:
            data = json.loads(path.read_text(encoding="utf-8"))
            self.assertIsInstance(data, dict, path.name)
            self.assertEqual(data.get("$schema"), SUPPORTED_DRAFT, path.name)
            self.assertTrue(isinstance(data.get("$id"), str) and data["$id"], path.name)
            self.assertTrue(isinstance(data.get("title"), str) and data["title"], path.name)
            self.assertEqual(_audit_schema_node(data, data), [], path.name)

    def test_hygiene_json_output_conforms_to_schema(self) -> None:
        self.assertIn("_make_violation", hygiene.__all__)
        schema = json.loads(
            (ROOT / "docs" / "schemas" / "hygiene-json.schema.json").read_text(encoding="utf-8")
        )

        # Real hygiene_check.check_repo(..., as_json=True) output against an empty dir
        # exercises the non-location fallback branch of _make_violation() quickly.
        with tempfile.TemporaryDirectory() as tmp:
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                violations = hygiene_check.check_repo(
                    pathlib.Path(tmp),
                    check_git_tracked=False,
                    as_json=True,
                )
        self.assertTrue(violations)
        real_out = json.loads(buf.getvalue())
        self.assertEqual(validate_json_schema(real_out, schema), [])
        self.assertIs(real_out["ok"], False)
        self.assertTrue(
            any(
                v["rule"] == "required-files" and v["file"] == "" and v["line"] is None
                for v in real_out["violations"]
            )
        )
        self.assertEqual(validate_json_schema({"ok": True, "violations": []}, schema), [])

        # Positive tests for BOTH branches of _make_violation().
        loc_v = _make_violation("doc-paths", "README.md:12: broken path", "Fix it")
        self.assertEqual(
            loc_v,
            {
                "rule": "doc-paths",
                "file": "README.md",
                "line": 12,
                "message": "broken path",
                "fix_cmd": "Fix it",
                "severity": "error",
            },
        )
        fallback_v = _make_violation("required-files", "LICENSE", "Restore it")
        self.assertEqual(
            fallback_v,
            {
                "rule": "required-files",
                "file": "",
                "line": None,
                "message": "LICENSE",
                "fix_cmd": "Restore it",
                "severity": "error",
            },
        )
        with_violations = {"ok": False, "violations": [loc_v, fallback_v]}
        self.assertEqual(validate_json_schema(with_violations, schema), [])

        # Negative tests.
        for key in ("ok", "violations"):
            missing = json.loads(json.dumps(with_violations))
            del missing[key]
            self.assertTrue(validate_json_schema(missing, schema), key)

        extra_top = json.loads(json.dumps(with_violations))
        extra_top["extra"] = 1
        self.assertTrue(validate_json_schema(extra_top, schema))

        bad_ok = json.loads(json.dumps(with_violations))
        bad_ok["ok"] = "false"
        self.assertTrue(validate_json_schema(bad_ok, schema))

        missing_v_field = json.loads(json.dumps(with_violations))
        del missing_v_field["violations"][0]["fix_cmd"]
        self.assertTrue(validate_json_schema(missing_v_field, schema))

        missing_severity = json.loads(json.dumps(with_violations))
        del missing_severity["violations"][0]["severity"]
        self.assertTrue(validate_json_schema(missing_severity, schema))

        bad_severity = json.loads(json.dumps(with_violations))
        bad_severity["violations"][0]["severity"] = "info"
        self.assertTrue(validate_json_schema(bad_severity, schema))

        extra_v_field = json.loads(json.dumps(with_violations))
        extra_v_field["violations"][1]["extra"] = "nope"
        self.assertTrue(validate_json_schema(extra_v_field, schema))

        bad_line = json.loads(json.dumps(with_violations))
        bad_line["violations"][0]["line"] = "12"
        self.assertTrue(validate_json_schema(bad_line, schema))

    def test_verify_json_output_conforms_to_schema(self) -> None:
        schema = json.loads(
            (ROOT / "docs" / "schemas" / "verify-json.schema.json").read_text(encoding="utf-8")
        )

        # 1. --dry-run --json --no-cargo
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.main(["--dry-run", "--no-cargo", "--json"])
        self.assertEqual(rc, 0)
        dry_run = json.loads(buf.getvalue())
        self.assertEqual(validate_json_schema(dry_run, schema), [])
        self.assertEqual(dry_run["base"], "origin/main")
        self.assertIs(dry_run["no_cargo"], True)
        self.assertIs(dry_run["no_x86"], False)
        self.assertIs(dry_run["skip_deny"], False)
        self.assertIs(dry_run["skip_machete"], False)
        self.assertIs(dry_run["skip_tests"], False)
        self.assertIs(dry_run["no_linters"], False)
        self.assertIs(dry_run["allow_network"], False)
        self.assertIs(dry_run["strict"], False)
        self.assertIs(dry_run["fix"], False)
        self.assertIs(dry_run["keep_going"], False)

        # DryRunPlan must require base and all effective boolean CLI flags.
        required_flags = (
            "base",
            "no_cargo",
            "no_x86",
            "skip_deny",
            "skip_machete",
            "skip_tests",
            "no_linters",
            "allow_network",
            "strict",
            "fix",
            "keep_going",
        )
        for key in required_flags:
            missing_flag = json.loads(json.dumps(dry_run))
            del missing_flag[key]
            self.assertTrue(validate_json_schema(missing_flag, schema), key)

        for key in (
            "no_cargo",
            "no_x86",
            "skip_deny",
            "skip_machete",
            "skip_tests",
            "no_linters",
            "allow_network",
            "strict",
            "fix",
            "keep_going",
        ):
            bad_flag_type = json.loads(json.dumps(dry_run))
            bad_flag_type[key] = "yes"
            self.assertTrue(validate_json_schema(bad_flag_type, schema), key)

        # DryRunPlan.plan must match the strict CiPlan schema.
        missing_plan_key = json.loads(json.dumps(dry_run))
        del missing_plan_key["plan"]["hook_hash"]
        self.assertTrue(validate_json_schema(missing_plan_key, schema))

        extra_plan_key = json.loads(json.dumps(dry_run))
        extra_plan_key["plan"]["unexpected"] = True
        self.assertTrue(validate_json_schema(extra_plan_key, schema))

        bad_plan_type = json.loads(json.dumps(dry_run))
        bad_plan_type["plan"]["hook_file_count"] = "many"
        self.assertTrue(validate_json_schema(bad_plan_type, schema))

        # 2. Passing run_steps --json
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                [verify.Step("ok-step", (sys.executable, "-c", "print('ok')"))],
                root=ROOT,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 0)
        pass_run = json.loads(buf.getvalue())
        self.assertEqual(validate_json_schema(pass_run, schema), [])

        # 3. Failing tools-tests run_steps --json with structured diagnostics
        fake_fail = (
            "======================================================================\n"
            "FAIL: test_sample (test_demo.DemoTests.test_sample)\n"
            "----------------------------------------------------------------------\n"
            "Traceback (most recent call last):\n"
            f'  File "{ROOT / "tools" / "test_demo.py"}", line 42, in test_sample\n'
            "    self.assertEqual(1, 2)\n"
            "AssertionError: 1 != 2\n"
        )
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify.run_steps(
                [
                    verify.Step(
                        "tools-tests",
                        (sys.executable, "-c", f"import sys; print({fake_fail!r}); sys.exit(1)"),
                    )
                ],
                root=ROOT,
                warnings=[],
                platform_name="linux",
                as_json=True,
            )
        self.assertEqual(rc, 1)
        fail_run = json.loads(buf.getvalue())
        self.assertEqual(validate_json_schema(fail_run, schema), [])
        self.assertEqual(fail_run["steps"][0]["tail"], "")
        self.assertEqual(len(fail_run["steps"][0]["diagnostics"]), 1)

        # 4. _emit_error JSON output
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = verify._emit_error("boom", platform_name="linux", as_json=True)
        self.assertEqual(rc, 1)
        err_out = json.loads(buf.getvalue())
        self.assertEqual(validate_json_schema(err_out, schema), [])

        # 5. StepResult.violations must match the 5-field Violation schema produced by _make_violation().
        valid_violation = _make_violation("doc-paths", "README.md:12: broken path", "Fix it")
        violation_run = {
            "ok": False,
            "platform": "linux",
            "total_s": 0.1,
            "warnings": [],
            "steps": [
                {
                    "name": "hygiene",
                    "ok": False,
                    "rc": 1,
                    "duration_s": 0.1,
                    "tail": "",
                    "violations": [valid_violation],
                }
            ],
        }
        self.assertEqual(validate_json_schema(violation_run, schema), [])
        bad_violation_run = json.loads(json.dumps(violation_run))
        del bad_violation_run["steps"][0]["violations"][0]["fix_cmd"]
        self.assertTrue(validate_json_schema(bad_violation_run, schema))
        extra_field_run = json.loads(json.dumps(violation_run))
        extra_field_run["steps"][0]["violations"][0]["extra"] = "nope"
        self.assertTrue(validate_json_schema(extra_field_run, schema))

    def test_example_configs_conform_to_schemas(self) -> None:
        libcurl_schema = json.loads(
            (ROOT / "docs" / "schemas" / "libcurl-pattern.schema.json").read_text(encoding="utf-8")
        )
        libcurl_example = json.loads(
            (ROOT / "docs" / "examples" / "patterns" / "MyGame-Win64-Shipping.exe.json").read_text(
                encoding="utf-8"
            )
        )
        self.assertEqual(validate_json_schema(libcurl_example, libcurl_schema), [])

        rh_schema = json.loads(
            (ROOT / "docs" / "schemas" / "rallyhere-config.schema.json").read_text(encoding="utf-8")
        )
        for p in sorted((ROOT / "docs" / "examples" / "rallyhere").rglob("*.json")):
            data = json.loads(p.read_text(encoding="utf-8"))
            self.assertEqual(validate_json_schema(data, rh_schema), [], p.as_posix())

    def test_ipc_schema_and_doc_sync_with_rust(self) -> None:
        ipc_schema = json.loads(
            (ROOT / "docs" / "schemas" / "ipc.schema.json").read_text(encoding="utf-8")
        )
        messages_rs = (
            ROOT / "crates" / "core" / "protocol" / "src" / "ipc" / "messages.rs"
        ).read_text(encoding="utf-8")
        notice_rs = (ROOT / "crates" / "core" / "protocol" / "src" / "ipc" / "notice.rs").read_text(
            encoding="utf-8"
        )
        ipc_doc = (ROOT / "docs" / "ipc-and-logging.md").read_text(encoding="utf-8")

        defs = ipc_schema["$defs"]
        schema_host = _extract_const_values(defs["HostMsg"], "t")
        schema_hook = _extract_const_values(defs["HookMsg"], "t")
        schema_win_input = _extract_const_values(defs["WinInput"], "kind")

        rust_host = _extract_rust_impl_wire_tags(messages_rs, "HostMsg", "t")
        rust_hook = _extract_rust_impl_wire_tags(messages_rs, "HookMsg", "t")
        # HookMsg::Note delegates to Notice::to_json(), which emits `"t" => "note"`.
        if "HookMsg::Note(" in messages_rs:
            rust_hook.add("note")
        rust_win_input = _extract_rust_impl_wire_tags(messages_rs, "WinInput", "kind")

        self.assertEqual(schema_host, rust_host)
        self.assertEqual(schema_hook, rust_hook)
        self.assertEqual(schema_win_input, rust_win_input)

        # InviteBlock and NoticeCode enum values.
        ib_m = re.search(r"impl\s+InviteBlock\s*\{(.*?)pub\s+fn\s+english", notice_rs, re.S)
        assert ib_m is not None
        rust_invite_blocks = set(re.findall(r'=>\s*"([a-z0-9_]+)"', ib_m.group(1)))
        self.assertEqual(set(defs["InviteBlock"]["properties"]["code"]["enum"]), rust_invite_blocks)

        nc_m = re.search(r"impl\s+NoticeCode\s*\{(.*?)pub\s+fn\s+parse", notice_rs, re.S)
        assert nc_m is not None
        rust_notice_codes = set(re.findall(r'=>\s*"([a-z0-9_]+)"', nc_m.group(1)))
        self.assertEqual(set(defs["NoticeCode"]["enum"]), rust_notice_codes)

        # docs/ipc-and-logging.md tables must match HostMsg and HookMsg wire tags.
        doc_host = _extract_markdown_section_tags(ipc_doc, "`HostMsg`")
        doc_hook = _extract_markdown_section_tags(ipc_doc, "`HookMsg`")
        self.assertEqual(doc_host, rust_host)
        self.assertEqual(doc_hook, rust_hook)

    def test_new_sdk_json_output_conforms_to_schema(self) -> None:
        schema = json.loads(
            (ROOT / "docs" / "schemas" / "new-sdk-json.schema.json").read_text(encoding="utf-8")
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            # Success without --wire
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = new_sdk.main(
                    [
                        "--name",
                        "acme_schema",
                        "--display",
                        "Acme Schema",
                        "--root",
                        str(root),
                        "--dry-run",
                        "--json",
                    ]
                )
            self.assertEqual(rc, 0)
            payload = json.loads(buf.getvalue())
            self.assertEqual(validate_json_schema(payload, schema), [])

            # Success with --wire
            buf_wire = io.StringIO()
            with contextlib.redirect_stdout(buf_wire):
                rc_wire = new_sdk.main(
                    [
                        "--name",
                        "acme_schema",
                        "--display",
                        "Acme Schema",
                        "--root",
                        str(root),
                        "--wire",
                        "--dry-run",
                        "--json",
                    ]
                )
            self.assertEqual(rc_wire, 0)
            payload_wire = json.loads(buf_wire.getvalue())
            self.assertEqual(validate_json_schema(payload_wire, schema), [])
            self.assertIn("wired_files", payload_wire)
            self.assertIs(payload_wire["requires_manual_steps"], True)

            # Error payload on stdout (matching verify.py), stderr silent
            err_out_buf = io.StringIO()
            err_stderr_buf = io.StringIO()
            with (
                contextlib.redirect_stdout(err_out_buf),
                contextlib.redirect_stderr(err_stderr_buf),
            ):
                rc_err = new_sdk.main(
                    [
                        "--name",
                        "hook_bad",
                        "--display",
                        "Bad",
                        "--root",
                        str(root),
                        "--json",
                    ]
                )
            self.assertEqual(rc_err, 2)
            self.assertEqual(err_stderr_buf.getvalue(), "")
            err_payload = json.loads(err_out_buf.getvalue())
            self.assertEqual(validate_json_schema(err_payload, schema), [])

        # Optional warnings array on SuccessResult
        self.assertEqual(
            validate_json_schema(
                {
                    "created_files": [],
                    "wired_files": [],
                    "warnings": ["WARN: skipped missing anchor"],
                    "checklist": "ok",
                },
                schema,
            ),
            [],
        )

        # Negative cases
        self.assertTrue(validate_json_schema({"created_files": []}, schema))
        self.assertTrue(
            validate_json_schema(
                {"created_files": [], "checklist": "ok", "extra": 1},
                schema,
            )
        )
        self.assertTrue(
            validate_json_schema(
                {"created_files": [], "warnings": "not-a-list", "checklist": "ok"},
                schema,
            )
        )
        self.assertTrue(
            validate_json_schema(
                {"created_files": [], "warnings": [123], "checklist": "ok"},
                schema,
            )
        )
        self.assertTrue(validate_json_schema({"error": "bad", "checklist": "ok"}, schema))
        self.assertTrue(validate_json_schema({"error": 123}, schema))

    def test_check_notices_json_output_conforms_to_schema(self) -> None:
        import check_notices

        schema = json.loads(
            (ROOT / "docs" / "schemas" / "check-notices-json.schema.json").read_text(
                encoding="utf-8"
            )
        )
        with tempfile.TemporaryDirectory() as tmp:
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = check_notices.main(["--root", tmp, "--json"])
            self.assertEqual(rc, 1)
            payload = json.loads(buf.getvalue())
            self.assertEqual(validate_json_schema(payload, schema), [])
            self.assertIs(payload["ok"], False)
            self.assertEqual(payload["resolution_mode"], "lockfile-bfs")

        self.assertEqual(
            validate_json_schema(
                {
                    "ok": True,
                    "count": 10,
                    "resolution_mode": "cargo-metadata",
                    "errors": [],
                },
                schema,
            ),
            [],
        )
        # Validate real --strict-metadata failure output against the schema.
        from unittest import mock

        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.lock").write_text(
                '[[package]]\nname = "alpha"\nversion = "1.0.0"\n', encoding="utf-8"
            )
            (root / "THIRD-PARTY-NOTICES.md").write_text(
                "## Rust crates linked into the program\n\n"
                "1 crates: linked builds\n\n"
                "- alpha 1.0.0 (MIT), https://example.com/alpha\n",
                encoding="utf-8",
            )
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/app"]\n', encoding="utf-8"
            )
            (root / "crates" / "app").mkdir(parents=True)
            (root / "crates" / "app" / "Cargo.toml").write_text(
                '[package]\nname = "app"\nversion = "0.1.0"\n\n[dependencies]\nalpha = "1.0"\n',
                encoding="utf-8",
            )
            buf = io.StringIO()
            with (
                mock.patch.object(check_notices.shutil, "which", return_value=None),
                contextlib.redirect_stdout(buf),
            ):
                rc = check_notices.main(["--root", str(root), "--json", "--strict-metadata"])
            self.assertEqual(rc, 1)
            strict_payload = json.loads(buf.getvalue())
            self.assertEqual(validate_json_schema(strict_payload, schema), [])
            self.assertIs(strict_payload["ok"], False)
            self.assertEqual(strict_payload["resolution_mode"], "cargo-metadata-failed")
        self.assertTrue(
            validate_json_schema(
                {
                    "ok": True,
                    "count": 10,
                    "resolution_mode": "unknown-mode",
                    "errors": [],
                },
                schema,
            )
        )

    def test_check_vendor_retour_json_output_conforms_to_schema(self) -> None:
        import check_vendor_retour

        schema = json.loads(
            (ROOT / "docs" / "schemas" / "check-vendor-retour-json.schema.json").read_text(
                encoding="utf-8"
            )
        )
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = check_vendor_retour.main(["--root", str(ROOT), "--json"])
        self.assertEqual(rc, 0)
        payload = json.loads(buf.getvalue())
        self.assertEqual(validate_json_schema(payload, schema), [])
        self.assertIs(payload["ok"], True)

        self.assertTrue(
            validate_json_schema(
                {"ok": False, "version": "", "count": -1, "errors": []},
                schema,
            )
        )


if __name__ == "__main__":
    unittest.main()
