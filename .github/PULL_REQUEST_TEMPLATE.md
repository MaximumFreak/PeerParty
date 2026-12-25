## Summary

<!-- Describe what this change does and why. -->

## Linked Issues

<!-- Use `Closes #<number>` (repeat for multiple: `Closes #12, closes #34`) to auto-close on merge, or `Refs #<number>` for partial work. Remove if none. -->
- Closes #

## Testing

- [ ] `python3 tools/verify.py` (full local CI-parity verification) passes with no new compiler warnings
- [ ] `just unit` (fast unit/loopback tests without rebuilding hook DLLs) passes when running targeted unit checks
- [ ] Manual verification (if applicable — note SDK, version, and setup such as two PCs, two local copies, or internet; game names are fine here for review but must stay out of code/comments/tests/docs)

## Checklist

- [ ] Focused on one logical change without unrelated edits or whole-file reformatting
- [ ] No game names in code, comments, tests, or docs
- [ ] No game/SDK binaries, headers, DLLs, or local paths committed
- [ ] New dependencies (if any) use a permissive licence and `THIRD-PARTY-NOTICES.md` is updated
- [ ] Internet addresses go through `crates/core/base/src/redact.rs`, own sockets register with `crates/core/base/src/own.rs`, and untrusted public-session inputs are bounded
