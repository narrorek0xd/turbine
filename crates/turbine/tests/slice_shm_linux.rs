//! The shared memory segment of a slice topic is sized by its own
//! `initial_max_len`, not by the largest topic in the node.
//!
//! Linux only: iceoryx2 keeps its POSIX shared memory in `/dev/shm`, so the
//! segment a publisher creates shows up there as a new file. This is the only
//! test in this binary, so no other test creates segments while it measures.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::fs;
use turbine::prelude::*;

#[derive(Debug, Default, Clone, Copy, ZeroCopySend)]
#[repr(C)]
struct FrameHeader {
    seq: u64,
    width: u32,
    height: u32,
}

const NV12_1080P: usize = 1920 * 1080 * 3 / 2;
const NV12_PREVIEW: usize = 320 * 180 * 3 / 2;

fn shm_files() -> HashMap<String, u64> {
    fs::read_dir("/dev/shm")
        .expect("/dev/shm is readable")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let size = e.metadata().ok()?.len();
            Some((e.file_name().to_string_lossy().into_owned(), size))
        })
        .collect()
}

/// Size of the largest `/dev/shm` file created by `f`: the publisher's data segment.
fn new_segment_size<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let before = shm_files();
    let r = f();
    let size = shm_files()
        .into_iter()
        .filter(|(name, _)| !before.contains_key(name))
        .map(|(_, size)| size)
        .max()
        .expect("publisher creation adds a shared memory file");
    (r, size)
}

#[test]
fn segment_size_follows_initial_max_len() {
    let ctx = TurbineContext::builder("camera")
        .namespace(format!("shm{}", std::process::id()))
        .build()
        .unwrap();

    let (_output, output_size) = new_segment_size(|| {
        ctx.create_slice_publisher::<u8, FrameHeader>(
            "camera/frame/output",
            SliceQos::new(NV12_1080P),
        )
        .unwrap()
    });
    let (_preview, preview_size) = new_segment_size(|| {
        ctx.create_slice_publisher::<u8, FrameHeader>(
            "camera/frame/preview",
            SliceQos::new(NV12_PREVIEW),
        )
        .unwrap()
    });

    // README estimate: len × size_of::<T>() × (max_loaned + max_subscribers × (queue + borrowed))
    let q = Qos::large_payload();
    let samples = 2 + q.max_subscribers * (q.queue_capacity + q.max_borrowed_samples);
    eprintln!(
        "output segment {output_size} B (estimate {}), preview segment {preview_size} B (estimate {})",
        NV12_1080P * samples,
        NV12_PREVIEW * samples,
    );

    assert!(
        output_size as usize >= NV12_1080P,
        "output segment holds a full frame"
    );
    assert!(
        preview_size as usize >= NV12_PREVIEW,
        "preview segment holds a preview frame"
    );
    // 1080p / 320×180 is 36×; allow a large margin for per-chunk headers and page rounding.
    assert!(
        preview_size * 10 < output_size,
        "preview segment ({preview_size} B) should be far smaller than the output one ({output_size} B)"
    );
}
