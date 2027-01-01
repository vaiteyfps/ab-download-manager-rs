# spin_on, without pin-utils

A copy of [spin_on 0.1.1](https://crates.io/crates/spin_on/0.1.1) by paulkernfeld (Apache-2.0 OR MIT, both licences are
here), upstream commit `1605b63506316d89722c650e3fac6fdb643c3ef9`. Slint 1.19 uses it while it compiles the windows of
the app; it is not a part of the finished program.

Why it is here: the published version needs `pin-utils`, which nobody maintains any more
([RUSTSEC-2026-0441](https://rustsec.org/advisories/RUSTSEC-2026-0441.html)), and there is no newer one.

What is different:

- `pin_utils::pin_mut!(future)` is now `core::pin::pin!(future)` from the standard library, and the dependency is gone;
- the deprecated `spin_loop_hint()` is now `core::hint::spin_loop()`, which does the same;
- one more test, for a future that must not be moved.

**When to delete it:** with the first Slint release that no longer uses `spin_on`. Slint replaced it on 2026-11-20
([pull request 15078](https://github.com/slint-ui/slint/pull/15078)), after 1.19.1. Then delete this folder, its line in
`members` and the `[patch.crates-io]` section in `rust/Cargo.toml`.
