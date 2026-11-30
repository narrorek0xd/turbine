# Changelog

All notable changes to the `turbine` crate. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the crate uses
[Semantic Versioning](https://semver.org/).

## [0.2.0] - Unreleased

### Added

- Slice publish/subscribe for variable-length payloads `[T]` with a typed user
  header `H` (`turbine::slice`): `TurbineContext::create_slice_publisher` /
  `create_slice_subscriber`, `SlicePublisher::{publish_slice, publish_slice_parts, loan_slice}`,
  `SliceSubscriber::receive`, `SliceSample`, `SliceSampleMut`, `SliceQos`, `SliceAllocation`.
  Built on iceoryx2's native slice API; one copy into shared memory, no stack temporaries.
- `PubSubError::SliceTooLarge` for slices beyond a `SliceAllocation::Static` limit.
- `Qos::large_payload()`: queue 2, 2 borrowed samples, 1 publisher, 4 subscribers.
- Example `07_slice_pubsub` and a README section "Large Payloads / Slices" with the
  shared memory sizing formula.
- Embedded entity store compatible with JetBrains Xodus (`turbine::entitystore`,
  always built in, see `docs/entitystore/`).

### Fixed

- `Publisher::loan()` (and `publish()` / `publish_val()`, which use it) no longer
  builds `T::default()` on the stack before moving it into shared memory. The
  payload is now initialized in place through `PlacementDefault`, so payloads of
  several megabytes no longer overflow small thread stacks. The `Default` bound
  on `create_publisher` stays for compatibility but is not used by `loan()`.

### Changed

- README: documented how topic names map to iceoryx service names
  (`camera/frame/output` → `camera_frame_output`) and which names collide.

## [0.1.0]

- Initial release: typed zero-copy publish/subscribe, request/response services,
  parameters, events, `TurbineNode` lifecycle, `TurbineRuntime` and `TurbineExecutor`.
