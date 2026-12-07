# Changelog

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
