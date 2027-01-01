"""Generates crates/hooks/hook_steam/src/steam/vt.rs: the vtable layout of every version of the Steam
interfaces peerparty wraps, from a folder of the Steamworks SDK's interface headers in
every historical version, one file per version (e.g. isteammatchmaking008.h).

    python tools/steam_vtables.py <headers folder> > crates/hooks/hook_steam/src/steam/vt.rs

Each version lists its methods in vtable order. MSVC lays out a class's virtuals in
declaration order, except that overloads are grouped at the first one's place in
reverse declaration order. A method whose parameters differ from the newest version's
gets a `~<argument count>` suffix ("SendMessages~3"): peerparty looks methods up by
name and implements the newest signature, so it leaves that slot alone unless it has
an implementation for that older shape too (on x86 the argument count decides how
much stack the method pops).

Valve sometimes added methods at the end of an interface without a new version string
(SteamUtils005 has 19, 20 and 23 methods across SDKs 1.07 to 1.23a). Steam's client
implements each version once, in its longest form, so where a version appears more than
once the longest shape is kept (each shorter one must be a prefix of it).

The SteamUtils, SteamUserStats, SteamApps, SteamUGC, SteamController, SteamInput and
SteamRemoteStorage tables were generated from Valve's SDK headers as Valve publishes them in its Proton
repository (lsteamclient/steamworks_sdk_*/isteam*.h, one copy per SDK release, put in
one folder with the SDK's name in front of each file's). That set starts at SDK 0.99,
so it lacks some older versions the other families' tables have: generate only the
families it adds, and keep the rest.
"""

import ast
import operator
import os
import re
import sys

from _vtable_common import (
    class_body,
    flatten_body,
    group_overloads,
    intern_names,
    norm_params,
    strip_comments,
)

FAMILIES = {
    # class prefix: (version string prefix, newest version's #define)
    "ISteamClient": ("SteamClient", "STEAMCLIENT_INTERFACE_VERSION"),
    "ISteamUser": ("SteamUser", "STEAMUSER_INTERFACE_VERSION"),
    "ISteamFriends": ("SteamFriends", "STEAMFRIENDS_INTERFACE_VERSION"),
    "ISteamMatchmaking": ("SteamMatchMaking", "STEAMMATCHMAKING_INTERFACE_VERSION"),
    "ISteamNetworking": ("SteamNetworking", "STEAMNETWORKING_INTERFACE_VERSION"),
    "ISteamNetworkingSockets": (
        "SteamNetworkingSockets",
        "STEAMNETWORKINGSOCKETS_INTERFACE_VERSION",
    ),
    "ISteamNetworkingMessages": (
        "SteamNetworkingMessages",
        "STEAMNETWORKINGMESSAGES_INTERFACE_VERSION",
    ),
    "ISteamNetworkingUtils": ("SteamNetworkingUtils", "STEAMNETWORKINGUTILS_INTERFACE_VERSION"),
    "ISteamGameServer": ("SteamGameServer", "STEAMGAMESERVER_INTERFACE_VERSION"),
    "ISteamMatchmakingServers": (
        "SteamMatchMakingServers",
        "STEAMMATCHMAKINGSERVERS_INTERFACE_VERSION",
    ),
    "ISteamUtils": ("SteamUtils", "STEAMUTILS_INTERFACE_VERSION"),
    "ISteamUserStats": ("STEAMUSERSTATS_INTERFACE_VERSION", "STEAMUSERSTATS_INTERFACE_VERSION"),
    "ISteamApps": ("STEAMAPPS_INTERFACE_VERSION", "STEAMAPPS_INTERFACE_VERSION"),
    "ISteamUGC": ("STEAMUGC_INTERFACE_VERSION", "STEAMUGC_INTERFACE_VERSION"),
    "ISteamController": ("SteamController", "STEAMCONTROLLER_INTERFACE_VERSION"),
    "ISteamInput": ("SteamInput", "STEAMINPUT_INTERFACE_VERSION"),
    "ISteamRemoteStorage": (
        "STEAMREMOTESTORAGE_INTERFACE_VERSION",
        "STEAMREMOTESTORAGE_INTERFACE_VERSION",
    ),
}
# The Steamworks SDK defines STEAMNETWORKINGSOCKETS_ENABLE_SDR (steamnetworkingtypes.h):
# the relay and ping methods are in Steam's networking interfaces.
DEFINED = {"STEAM_WIN32", "_WIN32", "WIN32", "STEAMNETWORKINGSOCKETS_ENABLE_SDR"}


_CMP_OPS = {
    ast.Eq: operator.eq,
    ast.NotEq: operator.ne,
    ast.Lt: operator.lt,
    ast.LtE: operator.le,
    ast.Gt: operator.gt,
    ast.GtE: operator.ge,
}
_BIN_OPS = {
    ast.Add: operator.add,
    ast.Sub: operator.sub,
    ast.Mult: operator.mul,
    ast.BitAnd: operator.and_,
    ast.BitOr: operator.or_,
    ast.BitXor: operator.xor,
    ast.LShift: operator.lshift,
    ast.RShift: operator.rshift,
}


def _eval_node(node):
    if isinstance(node, ast.Constant) and isinstance(node.value, (int, bool)):
        return int(node.value)
    if isinstance(node, ast.UnaryOp):
        val = _eval_node(node.operand)
        if isinstance(node.op, ast.Not):
            return int(not val)
        if isinstance(node.op, ast.UAdd):
            return +val
        if isinstance(node.op, ast.USub):
            return -val
        raise ValueError(f"unsupported unary op: {type(node.op).__name__}")
    if isinstance(node, ast.BoolOp):
        if isinstance(node.op, ast.And):
            return int(all(_eval_node(v) for v in node.values))
        if isinstance(node.op, ast.Or):
            return int(any(_eval_node(v) for v in node.values))
        raise ValueError(f"unsupported bool op: {type(node.op).__name__}")
    if isinstance(node, ast.Compare):
        left = _eval_node(node.left)
        for op, comparator in zip(node.ops, node.comparators, strict=True):
            fn = _CMP_OPS.get(type(op))
            if fn is None:
                raise ValueError(f"unsupported compare op: {type(op).__name__}")
            right = _eval_node(comparator)
            if not fn(left, right):
                return 0
            left = right
        return 1
    if isinstance(node, ast.BinOp):
        fn = _BIN_OPS.get(type(node.op))
        if fn is None:
            raise ValueError(f"unsupported bin op: {type(node.op).__name__}")
        return int(fn(_eval_node(node.left), _eval_node(node.right)))
    raise ValueError(f"unsupported AST node: {type(node).__name__}")


def condition(expr):
    """An #if / #elif expression, as the C preprocessor reads it: defined(X) and
    defined X against DEFINED, numbers, !, &&, ||, comparisons and parentheses; any
    other name is 0."""
    e = re.sub(
        r"\bdefined\s*\(\s*(\w+)\s*\)|\bdefined\s+(\w+)",
        lambda m: "1" if (m.group(1) or m.group(2)) in DEFINED else "0",
        expr,
    )
    e = e.replace("&&", " and ").replace("||", " or ")
    e = re.sub(r"!(?!=)", " not ", e)
    e = re.sub(
        r"\b[A-Za-z_]\w*\b", lambda m: m.group(0) if m.group(0) in ("and", "or", "not") else "0", e
    )
    e = re.sub(r"\b(\d+)[uUlL]+\b", r"\1", e)
    if not re.fullmatch(r"[\d\s()<>=!andortn]*", e):
        return False
    try:
        tree = ast.parse(e, mode="eval")
        return bool(_eval_node(tree.body))
    except (SyntaxError, ValueError, TypeError, ZeroDivisionError, OverflowError):
        return False


def preprocess(text):
    text = strip_comments(text)
    # Each open #if: [this branch on, some branch of it already taken].
    out, stack = [], []
    for line in text.split("\n"):
        s = line.strip()
        m = re.match(r"#\s*(ifdef|ifndef|if|elif|else|endif)\b\s*(.*)", s)
        if m:
            kind, arg = m.group(1), m.group(2).strip()
            if kind == "ifdef":
                on = arg in DEFINED
                stack.append([on, on])
            elif kind == "ifndef":
                on = arg not in DEFINED
                stack.append([on, on])
            elif kind == "if":
                on = condition(arg)
                stack.append([on, on])
            elif kind == "elif":
                on = not stack[-1][1] and condition(arg)
                stack[-1] = [on, stack[-1][1] or on]
            elif kind == "else":
                stack[-1] = [not stack[-1][1], True]
            elif kind == "endif":
                stack.pop()
            continue
        if all(on for on, _ in stack):
            out.append(line)
    return "\n".join(out)


class Sig(tuple):
    """A method's signature: (parameter types, return type, const). len() is the
    parameter count (what `~N` names say)."""

    def __new__(cls, params, ret, const):
        t = super().__new__(cls, (tuple(params), ret, const))
        return t

    def __len__(self):
        return len(self[0])


def methods(body):
    # Strip nested braces (inline helpers) so only declarations remain.
    flat = flatten_body(body)
    found = []
    pat = re.compile(
        r"STEAMWORKS_STRUCT_RETURN_(\d)\s*\(([^)]*)\)"
        r"|virtual\s+([^;()]*?)\b(\w+)\s*\(([^()]*(?:\([^()]*\)[^()]*)*)\)\s*(?:const)?\s*=\s*0\s*;",
        re.S,
    )
    for m in pat.finditer(flat):
        if m.group(1):
            args = [a.strip() for a in m.group(2).split(",")]
            name = args[1]
            types = tuple(args[2::2])
            found.append((name, Sig(types, args[0], False)))
        else:
            # The signature: the parameters' types, the return type and constness
            # (a method whose return type changed is another method in that slot).
            ret = re.sub(r"\s+", " ", m.group(3).replace("*", " * ").replace("&", " & ")).strip()
            const = bool(re.search(r"\)\s*const\s*=\s*0\s*;$", m.group(0)))
            params = norm_params(m.group(5), strip_prefix=r"\bSTEAM_\w+\s*\([^()]*\)")
            found.append((m.group(4), Sig(params, ret, const)))
    return group_overloads(found)


def main(sdk):
    tables: list[tuple[str, list[str]]] = []
    for prefix, (vprefix, newest_define) in FAMILIES.items():
        versions = []
        for f in sorted(os.listdir(sdk)):
            path = os.path.join(sdk, f)
            with open(path, encoding="utf-8", errors="replace") as fh:
                text = preprocess(fh.read())
            for cls in re.findall(r"\bclass\s+(%s(\d{3})?)\s*(?::[^{]*)?\{" % prefix, text):
                name, num = cls
                body = class_body(text, name)
                if body is None:
                    continue
                if num:
                    version = vprefix + num
                else:
                    d = re.search(r'#define\s+%s\s+"(\w+)"' % newest_define, text)
                    if not d:
                        continue
                    version = d.group(1)
                versions.append((version, methods(body)))
        versions.sort(key=lambda v: v[0])
        if not versions:
            continue
        # One shape per version: the longest, which every other must start like.
        longest: dict[str, list[tuple[str, Sig]]] = {}
        for version, ms in versions:
            kept = longest.get(version)
            if kept is None or len(ms) > len(kept):
                short, longer = (kept or []), ms
                longest[version] = ms
            else:
                short, longer = ms, kept
            if [n for n, _ in short] != [n for n, _ in longer[: len(short)]]:
                sys.stderr.write("%s: shapes differ, not just added methods\n" % version)
        versions = sorted(longest.items())
        newest = dict(versions[-1][1])
        newest_overloaded = {
            n for n, _ in versions[-1][1] if sum(1 for m, _ in versions[-1][1] if m == n) > 1
        }
        for version, ms in versions:
            if any(v == version for v, _ in tables):
                continue
            names = []
            overloaded = {n for n, _ in ms if sum(1 for m, _ in ms if m == n) > 1}
            for n, sig in ms:
                if n in overloaded or n in newest_overloaded or newest.get(n) != sig:
                    names.append("%s~%d" % (n, len(sig)))
                else:
                    names.append(n)
            tables.append((version, names))
    emit(tables)


def emit(tables):
    """Prints vt.rs: each name once in NAMES, each version's slots as indices into it
    (a table of `&str`s costs 16 bytes a slot on x64 and a relocation each on x86)."""
    pool, index = intern_names(names for _, names in tables)
    print(
        "//! Generated by tools/steam_vtables.py from the Steamworks SDK interface headers, every"
    )
    print("//! historical version. Don't edit.")
    print("//!")
    print("//! Each Steam interface version's methods in vtable order, as indices into NAMES.")
    print("//! `~N` marks a slot whose signature differs from the newest version's (N arguments).")
    print()
    print("pub const NAMES: &[&str] = &[")
    for n in pool:
        print('    "%s",' % n)
    print("];")
    print()
    print("pub const TABLES: &[(&str, &[u16])] = &[")
    for version, names in tables:
        print('    ("%s", &[%s]),' % (version, ", ".join(str(index[n]) for n in names)))
    print("];")


if __name__ == "__main__":
    main(sys.argv[1])
