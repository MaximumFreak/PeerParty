"""Rust source, safety, FFI, size ratchet, and COM refcount hygiene checks.

Re-export facade over :mod:`rust_ffi`, :mod:`rust_safety`, and :mod:`rust_sizes`.
"""

from __future__ import annotations

from .rust_ffi import (  # noqa: F401
    _CATCH_FFI_CALL_RE,
    _DROPPED_LAST_ERROR_GUARD_RE,
    _find_fn_body_or_semi,
    check_bare_ffi,
    check_cross_crate_reaches,
    check_last_error_guard,
    check_raw_com_refcount,
)
from .rust_safety import (  # noqa: F401
    GLOB_REEXPORTS_BASELINE_REL,
    GLOB_REEXPORT_RE,
    _CFG_ATTR_NOT_TEST_DENY_RE,
    _REQUIRED_NON_TEST_DENY_LINTS,
    _UNWRAP_AFTER_CALL_RE,
    _collect_glob_reexports,
    _collect_undocumented_unsafe,
    _has_brittle_unwrap,
    _has_safety_comment,
    check_brittle_unwraps,
    check_glob_reexports,
    check_indexing_slicing_policy,
    check_raw_detours,
    check_raw_env_literals,
    check_test_env_mutations,
    check_unsafe_policy,
    check_unsafe_safety,
    check_untraced_mutexes,
    count_glob_reexports,
    count_undocumented_unsafe,
    tighten_glob_reexports_baseline,
    tighten_unsafe_safety_baseline,
)
from .rust_sizes import (  # noqa: F401
    _check_ratchet_baseline,
    _collect_file_sizes,
    _collect_long_fns,
    _iter_member_rs_files,
    _iter_src_rs_files,
    _tighten_ratchet_baseline,
    check_file_sizes,
    check_fn_sizes,
    iter_fn_scopes,
    scan_long_fns,
    tighten_file_size_baseline,
    tighten_fn_size_baseline,
)

__all__ = [
    "GLOB_REEXPORTS_BASELINE_REL",
    "GLOB_REEXPORT_RE",
    "check_bare_ffi",
    "check_brittle_unwraps",
    "check_cross_crate_reaches",
    "check_file_sizes",
    "check_fn_sizes",
    "check_glob_reexports",
    "check_indexing_slicing_policy",
    "check_last_error_guard",
    "check_raw_com_refcount",
    "check_raw_detours",
    "check_raw_env_literals",
    "check_test_env_mutations",
    "check_unsafe_policy",
    "check_unsafe_safety",
    "check_untraced_mutexes",
    "count_glob_reexports",
    "count_undocumented_unsafe",
    "iter_fn_scopes",
    "scan_long_fns",
    "tighten_file_size_baseline",
    "tighten_fn_size_baseline",
    "tighten_glob_reexports_baseline",
    "tighten_unsafe_safety_baseline",
]
