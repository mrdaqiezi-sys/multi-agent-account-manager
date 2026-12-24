# Third-party notices

Mr.Y Labs itself is licensed under Apache-2.0 (see `LICENSE`).

## Bundled Clash core (mihomo)

Mr.Y Labs bundles the **unmodified** mihomo proxy core binary
(renamed to `clash-core` / `libclashcore.so`) as a separate sidecar
process, the same way Clash Verge bundles its core. Subscription proxy
objects are handed to it verbatim in a generated YAML config; delay
tests use its external-controller API on loopback.

- Upstream: https://github.com/MetaCubeX/mihomo
- Version: v1.19.35 (pinned in `scripts/fetch-clash-core.mjs`,
  SHA-256 verified at fetch time for every platform asset)
- License: **GPL-3.0**. The full license text is available at
  https://www.gnu.org/licenses/gpl-3.0.txt and in the upstream
  repository (`LICENSE` file at tag `v1.19.35`).
- Corresponding source: the exact-version source is the upstream
  repository at tag `v1.19.35`
  (https://github.com/MetaCubeX/mihomo/releases/tag/v1.19.35),
  including the `vendor.tar.gz` / `toolchain.tar.gz` release assets
  for offline builds. No modifications are made to the binary.
- The core is a plain, replaceable file in the install directory
  (Windows/macOS) or `jniLibs/arm64-v8a/libclashcore.so` (Android).
  Users may extract, replace, study, modify and redistribute it under
  GPL-3.0; Mr.Y Labs imposes no additional restrictions on it.
- Mr.Y Labs is not affiliated with MetaCubeX or Clash Verge, and does
  not use their names for this product. No Clash Verge code is included;
  the integration is a clean-room implementation against the public
  mihomo configuration/API documentation.

## Bundled sing-box core

Mr.Y Labs also bundles sing-box (https://github.com/SagerNet/sing-box,
GPL-3.0) as a sidecar / in-process mobile library, pinned in
`scripts/fetch-sing-box.mjs`. Same source-availability terms as above
apply to that binary.
