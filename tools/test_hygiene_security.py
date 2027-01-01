#!/usr/bin/env python3
"""Unit tests for security hygiene checks (own-socket registration and IP redaction)."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import hygiene_check as hc  # noqa: E402


class HygieneSecurityTests(unittest.TestCase):
    def test_check_own_socket_registration_flags_unregistered_and_checks_staleness(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "good.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:0");\n'
                "    peerparty_core::own::tcp(1234).forever();\n"
                '    let _ = UdpSocket::bind("127.0.0.1:0");\n'
                "    peerparty_base::own::udp(1234).forever();\n"
                "}\n",
                encoding="utf-8",
            )
            (src / "bad.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:0");\n'
                '    let _ = UdpSocket::bind("127.0.0.1:0");\n'
                "}\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    fn t() { let _ = TcpListener::bind("127.0.0.1:0"); }\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "exempt.rs").write_text(
                'fn probe() { let _ = UdpSocket::bind("0.0.0.0:0"); }\n',
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(
                root,
                ["hook_demo/src"],
                allowlist=frozenset(
                    {
                        ("hook_demo/src/exempt.rs", "udp"),
                        ("hook_demo/src/missing.rs", "tcp"),
                    }
                ),
            )
            self.assertTrue(any("bad.rs:2" in e and "TcpListener::bind" in e for e in errs), errs)
            self.assertTrue(any("bad.rs:3" in e and "UdpSocket::bind" in e for e in errs), errs)
            self.assertTrue(any("missing.rs" in e and "Stale" in e for e in errs), errs)
            self.assertFalse(any("good.rs" in e for e in errs), errs)
            self.assertFalse(any("exempt.rs" in e for e in errs), errs)

    def test_check_own_socket_registration_flags_stale_allowlist_and_ignores_strings(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "now_own.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:0");\n'
                "    peerparty_core::own::tcp(1234).forever();\n"
                "}\n",
                encoding="utf-8",
            )
            (src / "str_only.rs").write_text(
                'fn doc() { let _ = "TcpListener::bind(0)"; }\n',
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(
                root,
                ["hook_demo/src"],
                allowlist=frozenset(
                    {
                        ("hook_demo/src/now_own.rs", "tcp"),
                        ("hook_demo/src/str_only.rs", "tcp"),
                    }
                ),
            )
            self.assertTrue(any("now_own.rs" in e and "own::tcp()" in e for e in errs), errs)
            self.assertTrue(
                any("str_only.rs" in e and "TcpListener::bind not found" in e for e in errs), errs
            )

    def test_check_own_socket_registration_count_aware_and_or_else_fallback(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "partial.rs").write_text(
                "fn start() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:1000");\n'
                "    peerparty_core::own::tcp(1000).forever();\n"
                '    let _ = TcpListener::bind("127.0.0.1:1001");\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "fallback_ok.rs").write_text(
                "fn start() {\n"
                '    let _ = UdpSocket::bind("127.0.0.1:2000")\n'
                '        .or_else(|_| UdpSocket::bind("127.0.0.1:0"));\n'
                "    peerparty_core::own::udp(2000).forever();\n"
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(root, ["hook_demo/src"], allowlist=frozenset())
            self.assertTrue(
                any(
                    "partial.rs:4" in e and "2 TcpListener::bind" in e and "only 1 own::tcp()" in e
                    for e in errs
                ),
                errs,
            )
            self.assertFalse(any("fallback_ok.rs" in e for e in errs), errs)

    def test_check_own_socket_registration_function_scoped(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "two_fns.rs").write_text(
                "fn registered() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:1000");\n'
                "    peerparty_core::own::tcp(1000).forever();\n"
                "    peerparty_core::own::tcp(1001).forever();\n"
                "}\n"
                "fn unregistered() {\n"
                '    let _ = TcpListener::bind("127.0.0.1:2000");\n'
                "}\n"
                "fn udp_reg() {\n"
                '    let _ = UdpSocket::bind("127.0.0.1:3000");\n'
                "    peerparty_base::own::udp(3000).forever();\n"
                "    peerparty_base::own::udp(3001).forever();\n"
                "}\n"
                "fn udp_unreg() {\n"
                '    let _ = UdpSocket::bind("127.0.0.1:4000");\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(root, ["hook_demo/src"], allowlist=frozenset())
            self.assertTrue(
                any("two_fns.rs:7" in e and "`unregistered()`" in e for e in errs), errs
            )
            self.assertTrue(any("two_fns.rs:15" in e and "`udp_unreg()`" in e for e in errs), errs)

    def test_check_own_socket_registration_single_line_fns(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "hook_demo" / "src"
            src.mkdir(parents=True)
            (src / "one_liners.rs").write_text(
                "fn reg() { peerparty_base::own::tcp(1000).forever(); }\n"
                'fn unreg() { let _ = TcpListener::bind("127.0.0.1:2000"); }\n',
                encoding="utf-8",
            )
            errs = hc.check_own_socket_registration(root, ["hook_demo/src"], allowlist=frozenset())
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("one_liners.rs:2", errs[0])
            self.assertIn("`unreg()`", errs[0])

    def test_check_ip_redaction_covers_println_writeln_dbg_and_unqualified_log_macros(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "macros.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr, dst: &mut String) {\n"
                '    println!("a {peer_addr}");\n'
                '    writeln!(dst, "b {remote_ip}");\n'
                "    dbg!(peer_addr);\n"
                '    info!("c {peer_addr}");\n'
                '    warn!("d {remote_ip}");\n'
                '    error!("e {peer_addr}");\n'
                '    debug!("f {remote_ip}");\n'
                '    trace!("g {peer_addr}");\n'
                '    println!("ok {}", redact::addr(peer_addr));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            for ln in range(2, 10):
                self.assertTrue(any(f"macros.rs:{ln}" in e for e in errs), (ln, errs))
            self.assertFalse(any("macros.rs:10" in e for e in errs), errs)

    def test_check_ip_redaction_flags_raw_and_allows_redacted_or_port(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "bad.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr) {\n"
                '    log!("got {peer_addr}");\n'
                '    self.note(format!("from {}", remote_ip));\n'
                "}\n",
                encoding="utf-8",
            )
            (src / "good.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr) {\n"
                '    log!("got {}", redact::addr(peer_addr));\n'
                '    log!("port {}", peer_addr.port());\n'
                '    log!("ok {remote_ip}", remote_ip = redact::addr(remote_ip));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            self.assertTrue(any("bad.rs:2" in e and "peer_addr" in e for e in errs), errs)
            self.assertTrue(any("bad.rs:3" in e and "remote_ip" in e for e in errs), errs)
            self.assertFalse(any("good.rs:2" in e for e in errs), errs)
            self.assertFalse(any("good.rs:3" in e for e in errs), errs)
            self.assertFalse(any("good.rs:4" in e for e in errs), errs)

    def test_check_ip_redaction_char_literals_raw_strings_single_arg_and_nested_redact(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "cases.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_ip: IpAddr, s: &str) {\n"
                "    log!(\"delim {}\", s.contains(')'), peer_addr);\n"
                '    log!(r#"raw {peer_addr}"#);\n'
                '    let _ = "log!(peer_addr)";\n'
                "    self.note(peer_addr.to_string());\n"
                '    self.note("plain message");\n'
                '    log!("{remote_ip}", helper(remote_ip = redact::addr(remote_ip)));\n'
                '    log!["bracket {peer_addr}"];\n'
                '    log!{"brace {peer_addr}"};\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            self.assertTrue(any("cases.rs:2" in e and "peer_addr" in e for e in errs), errs)
            self.assertFalse(any("cases.rs:4" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:5" in e and "peer_addr" in e for e in errs), errs)
            self.assertFalse(any("cases.rs:6" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:7" in e and "remote_ip" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:8" in e and "peer_addr" in e for e in errs), errs)
            self.assertTrue(any("cases.rs:9" in e and "peer_addr" in e for e in errs), errs)

    def test_check_ip_redaction_skips_cfg_test_and_respects_allowlist(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "a.rs").write_text(
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    fn t(peer_addr: SocketAddr) { log!("t {peer_addr}"); }\n'
                "}\n"
                'fn p(src_addr: SocketAddr) { log!("p {src_addr}"); }\n',
                encoding="utf-8",
            )
            self.assertEqual(
                hc.check_ip_redaction(
                    root, ["core/src"], allowlist=frozenset({("core/src/a.rs", "src_addr")})
                ),
                [],
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            self.assertEqual(len(errs), 1, errs)
            self.assertIn("a.rs:5", errs[0])

    def test_check_ip_redaction_catches_eprintln_and_tracing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "crates" / "app" / "demo" / "src"
            src.mkdir(parents=True)
            (src / "log.rs").write_text(
                "fn f(peer_addr: SocketAddr, client_ip: IpAddr) {\n"
                '    eprintln!("raw {peer_addr}");\n'
                '    tracing::info!("ip {}", client_ip);\n'
                '    tracing::warn!("ok {}", redact::addr(peer_addr));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["crates/app/demo/src"], allowlist=frozenset())
            self.assertTrue(any("log.rs:2" in e and "peer_addr" in e for e in errs), errs)
            self.assertTrue(any("log.rs:3" in e and "client_ip" in e for e in errs), errs)
            self.assertFalse(any("log.rs:4" in e for e in errs), errs)

    def test_check_ip_redaction_structured_tracing_and_print_eprint_write(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            src = root / "core" / "src"
            src.mkdir(parents=True)
            (src / "tracing_cases.rs").write_text(
                "fn f(peer_addr: SocketAddr, remote_addr: SocketAddr, buf: &mut String) {\n"
                '    info!(peer_addr = %peer_addr, "connected");\n'
                '    tracing::warn!(remote_addr = ?remote_addr, "drop");\n'
                "    tracing::info!(?peer_addr);\n"
                '    print!("a {peer_addr}");\n'
                '    eprint!("b {remote_addr}");\n'
                '    write!(buf, "c {peer_addr}");\n'
                '    tracing::info!(peer_addr = redact::addr(peer_addr), "{peer_addr}");\n'
                '    tracing::info!(target: "net", "{peer_addr}");\n'
                '    tracing::info!(parent: span, "{remote_addr}");\n'
                '    info!(peer_addr = %redact::addr(peer_addr), "ok");\n'
                '    tracing::info!(port = peer_addr.port(), "ok");\n'
                '    write!(buf, "ok {}", redact::addr(peer_addr));\n'
                "}\n",
                encoding="utf-8",
            )
            errs = hc.check_ip_redaction(root, ["core/src"], allowlist=frozenset())
            for ln in range(2, 11):
                self.assertTrue(
                    any(f"tracing_cases.rs:{ln}" in e for e in errs),
                    (ln, errs),
                )
            for ln in range(11, 14):
                self.assertFalse(
                    any(f"tracing_cases.rs:{ln}" in e for e in errs),
                    (ln, errs),
                )

    def test_strip_redact_calls_ignores_parens_in_literals(self) -> None:
        from hygiene.security_checks import _strip_redact_and_safe_addr_calls

        self.assertEqual(
            _strip_redact_and_safe_addr_calls('redact::label(")", peer_addr)'),
            "",
        )
        self.assertEqual(
            _strip_redact_and_safe_addr_calls("redact::label(')', peer_addr)"),
            "",
        )
        self.assertIn(
            "remote_ip",
            _strip_redact_and_safe_addr_calls('redact::label(")", peer_addr), remote_ip'),
        )


if __name__ == "__main__":
    unittest.main()
