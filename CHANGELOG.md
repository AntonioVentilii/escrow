# Changelog

## [0.0.15](https://github.com/AntonioVentilii/escrow/compare/v0.0.14...v0.0.15) (2026-12-23)


### Documentation

* say the deals live in stable structures ([#151](https://github.com/AntonioVentilii/escrow/issues/151)) ([2efb61b](https://github.com/AntonioVentilii/escrow/commit/2efb61b6535401458adc49187d854fb0bca5e15a))


### Continuous Integration

* **checks:** cache cargo in the lint job ([#146](https://github.com/AntonioVentilii/escrow/issues/146)) ([d18e410](https://github.com/AntonioVentilii/escrow/commit/d18e4106adc09a22fe4fee689d139eb1cda6c424))
* **checks:** run the format job with a read-only token ([#147](https://github.com/AntonioVentilii/escrow/issues/147)) ([f7e4aa5](https://github.com/AntonioVentilii/escrow/commit/f7e4aa54fbf408763298ac85ccc4f4b8df63d6bd))

## [0.0.14](https://github.com/AntonioVentilii/escrow/compare/v0.0.13...v0.0.14) (2026-12-12)


### Documentation

* **disputes:** drop the issue number from the payout_ledger_fee doc comment ([#144](https://github.com/AntonioVentilii/escrow/issues/144)) ([91f93dd](https://github.com/AntonioVentilii/escrow/commit/91f93ddf0cf6fed30a6efd0fce5568e7b98cde60))

## [0.0.13](https://github.com/AntonioVentilii/escrow/compare/v0.0.12...v0.0.13) (2026-12-12)


### Continuous Integration

* **release:** embed the candid interface in the released wasm ([#142](https://github.com/AntonioVentilii/escrow/issues/142)) ([580b5f1](https://github.com/AntonioVentilii/escrow/commit/580b5f11a66d45afb29fc96aac665afe48c8f212))

## [0.0.12](https://github.com/AntonioVentilii/escrow/compare/v0.0.11...v0.0.12) (2026-12-12)


### Bug Fixes

* **deals:** let the claimer retry a tip whose payout failed ([#136](https://github.com/AntonioVentilii/escrow/issues/136)) ([fd906a4](https://github.com/AntonioVentilii/escrow/commit/fd906a4ff0cd47c83bf9232aa73e26800107f301)), closes [#132](https://github.com/AntonioVentilii/escrow/issues/132)
* **deals:** record each termination refund so a retry never pays it twice ([#138](https://github.com/AntonioVentilii/escrow/issues/138)) ([5f55125](https://github.com/AntonioVentilii/escrow/commit/5f551259827225d910796f39f51794b49e7ca921)), closes [#131](https://github.com/AntonioVentilii/escrow/issues/131)
* **disputes:** record the ledger fee each panel transfer actually paid ([#137](https://github.com/AntonioVentilii/escrow/issues/137)) ([84438e3](https://github.com/AntonioVentilii/escrow/commit/84438e375203b8708063e0a797bd51f0897ef1e2)), closes [#135](https://github.com/AntonioVentilii/escrow/issues/135)


### Performance Improvements

* **storage:** index deals and disputes so calls and sweeps stop scanning every deal ([#140](https://github.com/AntonioVentilii/escrow/issues/140)) ([a0dabb8](https://github.com/AntonioVentilii/escrow/commit/a0dabb84b1d981f69f4bd6085a55301e0e85dbd5))


### Documentation

* **disputes:** mend the endpoint table split by the pipe in withdraw_dispute ([#141](https://github.com/AntonioVentilii/escrow/issues/141)) ([f077c4d](https://github.com/AntonioVentilii/escrow/commit/f077c4dfb624edad463d279140adc562f23155c0))


### Tests

* integration` (147 passed). ([fd906a4](https://github.com/AntonioVentilii/escrow/commit/fd906a4ff0cd47c83bf9232aa73e26800107f301))

## [0.0.11](https://github.com/AntonioVentilii/escrow/compare/v0.0.10...v0.0.11) (2026-12-11)


### Bug Fixes

* **deals:** let cancel_deal return a deposit a failed create could not refund ([#128](https://github.com/AntonioVentilii/escrow/issues/128)) ([a605f4d](https://github.com/AntonioVentilii/escrow/commit/a605f4d7c114add374cfbfbf5039d63871800067))
* **disputes:** deduct the ledger fees the panel transfers actually cost ([#129](https://github.com/AntonioVentilii/escrow/issues/129)) ([6d15dbf](https://github.com/AntonioVentilii/escrow/commit/6d15dbf5eedcbe74185ad6b50aef5aa902886f93)), closes [#101](https://github.com/AntonioVentilii/escrow/issues/101)
* **ledger:** deduplicate retried transfers with created_at_time and a memo ([#130](https://github.com/AntonioVentilii/escrow/issues/130)) ([61c2f07](https://github.com/AntonioVentilii/escrow/commit/61c2f0730cbfff9e91e1d97523ce60ab75168801)), closes [#102](https://github.com/AntonioVentilii/escrow/issues/102)


### Documentation

* **fees:** say the escrow fee is charged only when a funded deal ends without arbitration ([#126](https://github.com/AntonioVentilii/escrow/issues/126)) ([4b476c2](https://github.com/AntonioVentilii/escrow/commit/4b476c2cba08d4157e30c46d33198aab75fb28d9))


### Tests

* integration` (128) pass. ([d3cc454](https://github.com/AntonioVentilii/escrow/commit/d3cc454dc13ab69edbce4cfcb86e7512eee74ebc))


### Miscellaneous Chores

* **cargo-deps-dev:** bump quinn-proto from 0.11.14 to 0.11.15 ([#133](https://github.com/AntonioVentilii/escrow/issues/133)) ([71e6174](https://github.com/AntonioVentilii/escrow/commit/71e6174ba3baa7e9580bb5aa304ffff609c1197a))
* **memory:** drop the guard against the layout from before stable structures ([#127](https://github.com/AntonioVentilii/escrow/issues/127)) ([d3cc454](https://github.com/AntonioVentilii/escrow/commit/d3cc454dc13ab69edbce4cfcb86e7512eee74ebc))

## [0.0.10](https://github.com/AntonioVentilii/escrow/compare/v0.0.9...v0.0.10) (2026-12-11)


### Features

* **admin:** collect the escrow fee of concluded deals into the treasury ([#123](https://github.com/AntonioVentilii/escrow/issues/123)) ([cb33194](https://github.com/AntonioVentilii/escrow/commit/cb331949c678d5d52a7870d80643c42ad50ca0da))
* **deals:** let each two-party deal choose what silence at expiry means ([#113](https://github.com/AntonioVentilii/escrow/issues/113)) ([f46592f](https://github.com/AntonioVentilii/escrow/commit/f46592fa9e56eee9d92427e271c5ca96b8c34360))
* **disputes:** hide arbitrator votes until the dispute is resolved ([#121](https://github.com/AntonioVentilii/escrow/issues/121)) ([c492570](https://github.com/AntonioVentilii/escrow/commit/c492570d43d5702513cb750fb21a6fa6f341eaf7))
* **disputes:** replace the arbitrators who do not vote instead of refunding the payer ([#115](https://github.com/AntonioVentilii/escrow/issues/115)) ([f69a529](https://github.com/AntonioVentilii/escrow/commit/f69a529da08efda11a971311d461d5d1de6bcb64))
* **memory:** keep deals, disputes and arbitrators in stable structures ([#124](https://github.com/AntonioVentilii/escrow/issues/124)) ([3afd037](https://github.com/AntonioVentilii/escrow/commit/3afd0376bae87c900bc4ef32137d42ff7297bfba))
* **reliability:** count deals as either party and limit new principals ([#122](https://github.com/AntonioVentilii/escrow/issues/122)) ([5f9b071](https://github.com/AntonioVentilii/escrow/commit/5f9b07104236173e4e79372d10b17600dff6655b))


### Bug Fixes

* **disputes:** let an expired deal wait for arbitrators, marked as such ([#116](https://github.com/AntonioVentilii/escrow/issues/116)) ([019c01f](https://github.com/AntonioVentilii/escrow/commit/019c01f23e22fd374c69f08d15ba198dbc8d1807))
* **icrc7:** keep parties, amount, title and note out of public token metadata ([#119](https://github.com/AntonioVentilii/escrow/issues/119)) ([6b0b094](https://github.com/AntonioVentilii/escrow/commit/6b0b0942ac738a30a0d9fbd483da77ce0ad2c9c7))


### Documentation

* describe the per-deal expiry policy instead of auto-YES ([#120](https://github.com/AntonioVentilii/escrow/issues/120)) ([5c9f0df](https://github.com/AntonioVentilii/escrow/commit/5c9f0df182b8e2579b7d7d6a11152ab16c1c9c99))


### Continuous Integration

* **checks:** commit formatting fixes in the format job ([#117](https://github.com/AntonioVentilii/escrow/issues/117)) ([84d0637](https://github.com/AntonioVentilii/escrow/commit/84d0637f2a6423bf753082802826bfd1b335dec8))


### Miscellaneous Chores

* **cargo-deps:** Bump candid from 0.10.27 to 0.10.40 ([#112](https://github.com/AntonioVentilii/escrow/issues/112)) ([bdefe79](https://github.com/AntonioVentilii/escrow/commit/bdefe79980afd3b8c5490e7e3d6f2aae4d57728b))
* **cargo-deps:** Bump the ic-cdk-kit group with 2 updates ([#110](https://github.com/AntonioVentilii/escrow/issues/110)) ([f334129](https://github.com/AntonioVentilii/escrow/commit/f33412950bd956ad029971808028f25ff82dd568))
* **github-actions:** Bump actions/checkout from 6.0.2 to 7.0.1 ([#107](https://github.com/AntonioVentilii/escrow/issues/107)) ([3529c81](https://github.com/AntonioVentilii/escrow/commit/3529c812311c4754f632b71c6576137670327b07))
* **github-actions:** Bump actions/download-artifact from 8.0.1 to 8.0.2 ([#105](https://github.com/AntonioVentilii/escrow/issues/105)) ([8fbdb09](https://github.com/AntonioVentilii/escrow/commit/8fbdb09937afc0df5245a3c7820993949c8d69ea))
* **github-actions:** Bump actions/upload-artifact from 7.0.1 to 7.0.2 ([#106](https://github.com/AntonioVentilii/escrow/issues/106)) ([d63c2d5](https://github.com/AntonioVentilii/escrow/commit/d63c2d5bd51bf5d6f30fe82f2141ba2a8cce5d31))
* **npm-deps-dev:** Bump prettier from 3.8.2 to 3.9.10 ([#108](https://github.com/AntonioVentilii/escrow/issues/108)) ([a279780](https://github.com/AntonioVentilii/escrow/commit/a279780a91b066a2ef43b7906c666d6eb16ca874))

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
