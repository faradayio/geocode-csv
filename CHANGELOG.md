# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.5.0-alpha.2] - 2026-12-03

### Fixed

- Server mode holds one BigTable connection instead of a pool of 48. A pooled connection only finishes connecting while requests are flowing, so a server whose requests arrived seconds apart answered most of them with `500 error checking BigTable for cached values`. The CSV pipeline, which reads the cache continuously, keeps its pool.

### Added

- Server mode logs the full cause chain of any request it answers with a 500.

### Security

- Updated `rustls`, `rustls-webpki`, `webpki-root-certs`, `tokio`, `url`, `ctutils` and `pulldown-cmark` to versions that fix their RustSec advisories, and replaced a yanked `pin-project-lite`.

## [1.5.0-alpha.1] - 2026-09-14

### Changed

- The BigTable cache now loads Application Default Credentials with `google-cloud-auth` and injects them into `bigtable_rs`. Impersonated service accounts and GitHub `external_account` files work. A missing or unparseable `GOOGLE_APPLICATION_CREDENTIALS` file is an error. The process never falls through to the `gcloud` CLI.

## [1.4.1-alpha.1] - 2026-09-01

### Added

- `libpostal` output now includes the `building` and `metro_station` columns, which the address parser can produce but which we previously discarded.
- `--refresh-failures-after-days`, `--refresh-failures-max-attempts`, optional `--refresh-successes-after-days`, and `--refresh-rate` re-geocode stale BigTable cache entries on the read path. Failures back off exponentially (`period * 2^attempts`) and stop after max attempts. A per-key-per-day rate cap bounds spend so a bulk-loaded backlog does not all come due on one day. New rows keep the legacy `N` payload so older binaries can still read them; refresh metadata is appended after that payload. If a success refresh comes back as no match, the prior success is kept.

### Changed

- Reworked the set of `libpostal` output columns to match the labels the address parser can actually emit (per `address_parser.h`). This removes ten columns that were always empty (`archipelago`, `continent`, `country_code`, `county`, `hamlet`, `municipality`, `neighbourhood`, `postal_city`, `region`, `village`), because they came from OpenCage's address-_formatting_ vocabulary rather than libpostal's parser vocabulary. This changes the columns emitted by `--include-libpostal`.
- Upgraded all dependencies to latest versions, including `bigtable_rs` 0.4, `reqwest` 0.13, `sha2` 0.11, `strum` 0.28, `clap` 4.6, `tikv-jemallocator` 0.7.
- Replaced hand-rolled `hyper`/`hyper-util`/`http-body-util`/`hyper-rustls` HTTP client for Smarty API with `reqwest`, removing four direct dependencies.
- Replaced `jemallocator` with `tikv-jemallocator`, the actively maintained fork.
- Replaced `lazy_static` with `std::sync::LazyLock` in `libpostal-sys` and `libpostal-rust`.
- Consolidated `strum` + `strum_macros` into `strum` with `derive` feature.
- Removed standalone `serde_derive` dependency (already re-exported by `serde` with `derive` feature).
- Bumped Rust edition from 2018 to 2021.

### Fixed

- When normalizing addresses, we no longer drop the secondary-unit designators `level` (e.g. "2nd Floor"), `staircase`, and `entrance` that libpostal parses out. These are now appended to the street, alongside `building`, so they reach the downstream geocoder instead of being silently discarded (the same class of bug as the earlier "city parsed as suburb" fix).
- `island` (e.g. "Maui") is now kept as part of the city during normalization instead of being dropped.

## [1.4.0] - 2024-04-26

### Added

- Added `--include-libpostal` to include `libpostal` output alongside another geocoder's output.

## [1.3.12] - 2023-08-26

### Fixed

- If we find a `\0` byte in cached data, try looking it up again. Also, report an error if the Smarty API ever returns a `\0` byte.

## [1.3.11] - 2023-08-20

### Security

- Roll back `serde_derive` to version 1.0.171 and pin it there, to avoid using [the new `serde_derive` that uses a pre-built binary compiler plugin](https://github.com/serde-rs/serde/issues/2538). The binary plugin has not been successfully reproduced from source when I last looked, and it represents an unacceptable security risk, since it can't be audited without disassembling the binary code. We'll need a longer-term plan for this.

## [1.3.10] - 2023-08-11

### Fixed

- In server mode, "prime" libpostal so that it doesn't take forever to process the first request.

## [1.3.9] - 2023-08-01

### Fixed

- Fix build by ignoring test that requires libpostal data.

## [1.3.8] - 2023-08-01

### Added

- `geocode-csv server` will now start a basic, experimental REST server.
- The `--cache-hits-only` flag can be used to bypass geocoding for a given backend where we're only interested normalizing addresses we already know about.

## [1.3.7] - 2023-05-22

### Added

- Use a `Justfile` to document and automate common maintainer tasks.

### Fixed

- Fixed an issue where libpostal would occasionally parse cities as suburbs. Thank you, Tom, for the PR!

## [1.3.6] - 2023-05-19

### Fixed

- Skip records with empty streets _after_ normalization.

## [1.3.5] - 2023-05-18

### Fixed

- Fix broken release build caused by incorrect use of `cfg!` macro.

## [1.3.4] - 2023-05-18

### Changed

- Added lots of debugging assertions to help detect potential memory overflows. None of these were the actual cause of the recent bugs, but the ones that we left in were nice to have.

### Fixed

- Fixed hang/memory overflow where we forwarded `&[Address]` bocks with no addresses to the cache layer.
- Updated to latest `cross` and installed `protoc` inside the Docker container.

## [1.3.3] - 2023-05-11

### Security

- Update all dependencies to see if we can get a clean build with no security advisories. None of the advisories looked like they should affect normal usage, but it's better to fix them.

## [1.3.2] - 2023-05-11

### Fixed

- Do not attempt to geocode empty addresses. This has recently started causing SmartyStreets to return an error.

## [1.3.1] - 2022-10-26

### Changed

- The build process now requires at least `cmake 3.12` or so, which breaks Ubuntu 18.04 unless you use a PPA.
- We now require `protobuf-compiler` to build.

### Fixed

- Update dependencies to fix minor security advisories.
- Updated a bunch of dependencies, including BigTable client used for caching.

## [1.3.0] - 2022-06-29

### Fixed

- Retries now use exponential backoff. This means that we should now give up after about 30 seconds, instead of 10 or 12 like before.

### Added

- `--max-retries` can now be used to control how many times we retry before giving up.

## [1.2.0] - 2022-06-28

### Added

- `--max-addresses-per-second` allows specifying a rate limit for any external geocoder. This is particularly useful with services like Smarty that impose their own rate limits.

## [1.1.0] - 2022-02-23

### Added

- Report metric `geocodecsv.selected_errors.count`, which breaks down particularly interesting errors by `component` and `cause`. We focus on reporting this information for remote APIs, currently including BigTable and Smarty. This is meant to supplement the existing `geocodecsv.chunks_retried.total` and `geocodecsv.chunks_failed.total` metrics, which already report generic error statistics, but which can't say _what_ failed or _why_.

## [1.1.0-rc.1] - 2022-02-17

### Fixed

- Renabled Mac M1 builds after fixing cross-compilation of `libpostal`.

## [1.1.0-alpha.2] - 2022-02-16

### Changed

- Disabled Mac M1 builds until we get cross-compilation working with `libpostal`. This will allow us to test other platforms.

## [1.1.0-alpha.1] - 2022-02-16

### Changed

- Renamed `--cache-record-keys` to `--cache-output-keys`.

### Fixed

- Cleaned up packaging, build and CI.

## Internal-only releases - 2022-02-03

Internal-only releases identified as either 1.0.2 or 2.0.0-alpha.1. No official binaries were ever built, and this exact release does not exist in `git` history. Included for completeness.

### Added

- Support for "geocoding" using `libpostal`. This returns parsed and normalized address fields, but no lat/lon data. To use this, pass `--geocoder=libpostal`.
- Optionally normalize addresses using `libpostal` when using other geocoders.
- We can now cache data using either Redis or BigTable.
  - You can use `--cache-record-keys` to output the cache keys.
- We now calculate extensive geocoding metrics, and can either print them to standard output, or send them to NewRelic.

### Changed

- `SMARTY_AUTH_ID` is now preferred over `SMARTYSTREETS_AUTH_ID` (though both will be supported).
- `SMARTY_AUTH_TOKEN` is now preferred over `SMARTYSTREETS_AUTH_TOKEN` (though both will be supported).
- `--smarty-license` is now preferred over `--license` (though both will be supported).

## [1.0.2] - 2021-12-16

### Changed

- New naming convention for release ZIP files.

## [1.0.1] - 2021-12-15

### Added

- New binary builds for ARM/M1 Macs.

### Changed

- The downloadable `*.zip` files now include both the CPU and the OS in the name. Downloading scripts will need to be adjusted.
- We now use `rustls` instead of OpenSSL internally. This shouldn't change anything, but it's a significant change.

### Fixed

- Restored missing binaries for existing platforms by switching to GitHub CI.

## [1.0.0] - 2021-12-13

Bumping number to v1.0.0 because this has been running fine in production for quite.

### Added

- Support `--match enhanced`. This only works for appropriate SmartyStreets plans.

### Fixed

- Updated dependencies to fix several CVEs reported by `cargo deny`. I do not believe that any of these CVEs actually affected `geocode-csv` in practice, but better safe than sorry.

## [0.3.0-beta.5] - 2021-05-21

### Changed

- Updated to latest `tokio` and `hyper` libraries. This represents a major change to some of our core libraries, but it means that we're finally on stable `tokio` and not a pre-release.
- Replaced error-reporting code, so some error output might look different.

## [0.3.0-beta.4] - 2021-05-20 [YANKED]

This build has released binaries, but the version number wasn't updated, at it still claims to be v0.3.0-beta.3. Since the code is identical, this isn't the end of the world.

### Fixed

- Fixed Travis CI build.

## [0.3.0-beta.3] - 2021-05-20

### Fixed

- Rebuild with modern Rust toolchain.

## [0.3.0-beta.2] - 2021-05-20

### Added

- Added a `--license` option to enable use of rooftop geocoding.

### Security

- Fixed a number of security advisories in supporting libraries. None of these appear to have been easily exploitable using an invalid CSV file as input.
