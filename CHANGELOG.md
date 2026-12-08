# Changelog

## [0.0.9](https://github.com/AntonioVentilii/escrow/compare/v0.0.8...v0.0.9) (2026-12-08)


### Features

* **deals:** fees per accepted ledger, with ckBTC, ckETH and ckUSDC ([#82](https://github.com/AntonioVentilii/escrow/issues/82)) ([8ca3538](https://github.com/AntonioVentilii/escrow/commit/8ca3538ebb1c6ed4a1c92ce9390886fd7e7d26ac))
* **deals:** snapshot the token's symbol, name and decimals on each deal ([#103](https://github.com/AntonioVentilii/escrow/issues/103)) ([412c3ab](https://github.com/AntonioVentilii/escrow/commit/412c3ab182dd4b3e722ec02009d580a9999bf604))
* **disputes:** cap evidence per submitter with TooMuchEvidence ([#79](https://github.com/AntonioVentilii/escrow/issues/79)) ([84e7875](https://github.com/AntonioVentilii/escrow/commit/84e7875662e5c70554cad6ff8dcaf6de7fecb7bc))


### Bug Fixes

* **deals:** accept deals only on listed ledgers ([#80](https://github.com/AntonioVentilii/escrow/issues/80)) ([ca9f0e1](https://github.com/AntonioVentilii/escrow/commit/ca9f0e14c245970e70c01a8fbc9fed9b21bbf265))
* **deals:** finish a payout that stopped between its two transfers ([#95](https://github.com/AntonioVentilii/escrow/issues/95)) ([7427324](https://github.com/AntonioVentilii/escrow/commit/7427324390fec75d6d57ed338bb6959f961fa50f))
* **deals:** release the per-deal lock on drop, so a trap cannot leave it held ([#94](https://github.com/AntonioVentilii/escrow/issues/94)) ([de5d57c](https://github.com/AntonioVentilii/escrow/commit/de5d57cb6341951debbb4f7412180cecb419e900))
* **deals:** store no deal when the creator's deposit fails ([#76](https://github.com/AntonioVentilii/escrow/issues/76)) ([0ec013c](https://github.com/AntonioVentilii/escrow/commit/0ec013cbc63e947d009e3869a7d0f8ad3929bb65))
* **disputes:** score arbitrators only once the dispute is paid out ([#78](https://github.com/AntonioVentilii/escrow/issues/78)) ([5fa0734](https://github.com/AntonioVentilii/escrow/commit/5fa0734e0dfceafc7489781e7eccb0685e42b825))
* **housekeeping:** take sweep batches in turn and cap process_expired_deals ([#77](https://github.com/AntonioVentilii/escrow/issues/77)) ([2675d84](https://github.com/AntonioVentilii/escrow/commit/2675d848125a796f5b4255077c7f95c221d7de06))


### Code Refactoring

* **deals:** return the locked call directly, with no result variable ([#96](https://github.com/AntonioVentilii/escrow/issues/96)) ([26ac747](https://github.com/AntonioVentilii/escrow/commit/26ac747f2e480c6c53c520ca290407227ccb0454))
* **ledger:** convert candid Nat with try_from instead of hand-rolled parsing ([#97](https://github.com/AntonioVentilii/escrow/issues/97)) ([7dee6b6](https://github.com/AntonioVentilii/escrow/commit/7dee6b6c64056d77f895c93782508cb0a0038a21))


### Documentation

* name with_deal as the storage accessor, with_deals_mut does not exist ([#98](https://github.com/AntonioVentilii/escrow/issues/98)) ([94bcd00](https://github.com/AntonioVentilii/escrow/commit/94bcd00f3fdf3545eb0e8228b91ce2ead39ccf0c))


### Tests

* integration` (89 passed) green locally. ([5fa0734](https://github.com/AntonioVentilii/escrow/commit/5fa0734e0dfceafc7489781e7eccb0685e42b825))
* integration` (90 passed) green locally. ([84e7875](https://github.com/AntonioVentilii/escrow/commit/84e7875662e5c70554cad6ff8dcaf6de7fecb7bc))
* integration` (90 passed) green locally. ([0ec013c](https://github.com/AntonioVentilii/escrow/commit/0ec013cbc63e947d009e3869a7d0f8ad3929bb65))
* integration` (93 passed) and `scripts/demo.sh` green locally. ([8ca3538](https://github.com/AntonioVentilii/escrow/commit/8ca3538ebb1c6ed4a1c92ce9390886fd7e7d26ac))

## [0.0.8](https://github.com/AntonioVentilii/escrow/compare/v0.0.7...v0.0.8) (2026-12-07)


### Features

* **admin:** expose public get_fees query for current fee schedule ([19309d0](https://github.com/AntonioVentilii/escrow/commit/19309d0fe09e173889cc5fae634c902b9e0858a7))
* **scripts:** add a local end-to-end demo ([#67](https://github.com/AntonioVentilii/escrow/issues/67)) ([7b7908e](https://github.com/AntonioVentilii/escrow/commit/7b7908e5ef1485bea471c8be4e5656c19d447148))


### Bug Fixes

* **deals:** reject a first consent on an expired deal ([#64](https://github.com/AntonioVentilii/escrow/issues/64)) ([5b65cff](https://github.com/AntonioVentilii/escrow/commit/5b65cffce279a99d3c371e544cd81a72bcb69a06))
* **deals:** settle tip claims without a dispute reserve ([#63](https://github.com/AntonioVentilii/escrow/issues/63)) ([ee56942](https://github.com/AntonioVentilii/escrow/commit/ee5694253ac293c00f063b44811d2c7c30cc2255))
* **disputes:** pay the panel from the reserves and return the unused reserve ([#62](https://github.com/AntonioVentilii/escrow/issues/62)) ([68a5202](https://github.com/AntonioVentilii/escrow/commit/68a520243caa8ceed7c7b39cb04e913733948f6e))


### Documentation

* align agent docs, RFC status and API notes with the code ([#66](https://github.com/AntonioVentilii/escrow/issues/66)) ([219f193](https://github.com/AntonioVentilii/escrow/commit/219f1939e1f94568fa19e76530149383d01cc02b))
* explain what the escrow is, who it is for and why it runs on ICP ([#65](https://github.com/AntonioVentilii/escrow/issues/65)) ([4db2d55](https://github.com/AntonioVentilii/escrow/commit/4db2d55d5026a50cde9f44df894e521270b4fe5f))
* fix links to other repositories that do not resolve ([#72](https://github.com/AntonioVentilii/escrow/issues/72)) ([1c96a8a](https://github.com/AntonioVentilii/escrow/commit/1c96a8a9a420ce342840da50cf290cf59d5a82e2))


### Continuous Integration

* keep test jobs off cargo-binstall and bound every job's runtime ([#68](https://github.com/AntonioVentilii/escrow/issues/68)) ([af7bd43](https://github.com/AntonioVentilii/escrow/commit/af7bd437150d87aa84754973158221d3cb1699b5))
* **release:** keep the release-please changelog out of prettier ([#75](https://github.com/AntonioVentilii/escrow/issues/75)) ([961b69f](https://github.com/AntonioVentilii/escrow/commit/961b69f5651c6f6534ca0f5608002c1ca097fec6))
* **release:** manage versions and releases with release-please ([#73](https://github.com/AntonioVentilii/escrow/issues/73)) ([bab906f](https://github.com/AntonioVentilii/escrow/commit/bab906f5fd0192e4676c9edf4b533116bbf7f31a))


### Miscellaneous Chores

* **cargo-deps:** Bump rand from 0.9.2 to 0.9.5 ([#71](https://github.com/AntonioVentilii/escrow/issues/71)) ([e2f8af4](https://github.com/AntonioVentilii/escrow/commit/e2f8af430f48b8776e1e0a1c7de1c8682367c7a7))
* **cargo-deps:** Bump rustls from 0.23.37 to 0.23.48 ([#69](https://github.com/AntonioVentilii/escrow/issues/69)) ([bda7613](https://github.com/AntonioVentilii/escrow/commit/bda7613e89e1558b9a2b236d58170d41bc5352c2))
