//! Example 07: variable-length slices with a typed header (camera frames).
//!
//! Demonstrates:
//! - `SlicePublisher<u8, FrameHeader>` / `SliceSubscriber<u8, FrameHeader>`
//! - `publish_slice`: header + one buffer, one copy into shared memory
//! - `publish_slice_parts`: header + several buffers (NV12 Y and UV planes), one copy
//! - `loan_slice`: a zeroed slice filled in place
//! - frames of different sizes on the same topic

use log::info;
use turbine::prelude::*;

/// Frame metadata carried next to the pixel data. Kept small and `Copy`.
#[derive(Debug, Default, Clone, Copy, PartialEq, ZeroCopySend)]
#[repr(C)]
pub struct FrameHeader {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    /// 0 = gray8, 1 = NV12
    pub format: u32,
}

const MAX_W: usize = 1280;
const MAX_H: usize = 720;
const NV12_MAX: usize = MAX_W * MAX_H * 3 / 2;

fn main() -> Result<(), TurbineError> {
    simple_logger::SimpleLogger::new().init().ok();
    info!("=== Turbine Example: 07_slice_pubsub ===");

    let camera = TurbineContext::builder("camera_node").build()?;
    let viewer = TurbineContext::builder("viewer_node").build()?;

    // Up to one 720p NV12 frame per sample; single owner, 2-deep queue.
    let qos = SliceQos::new(NV12_MAX);
    let publisher = camera.create_slice_publisher::<u8, FrameHeader>("camera/frame/output", qos)?;
    let subscriber =
        viewer.create_slice_subscriber::<u8, FrameHeader>("camera/frame/output", qos)?;
    info!("publisher limit: {} bytes per frame", publisher.max_len());

    // 1. One buffer: a 640x360 gray frame.
    let gray = vec![0x40u8; 640 * 360];
    publisher.publish_slice(
        &FrameHeader {
            seq: 0,
            width: 640,
            height: 360,
            format: 0,
        },
        &gray,
    )?;
    print_frames(&subscriber)?;

    // 2. Several buffers: Y and UV planes of a 720p NV12 frame, as a decoder
    //    or GStreamer would hand them out. Copied once, back to back.
    let y_plane = vec![0x10u8; MAX_W * MAX_H];
    let uv_plane = vec![0x80u8; MAX_W * MAX_H / 2];
    publisher.publish_slice_parts(
        &FrameHeader {
            seq: 1,
            width: 1280,
            height: 720,
            format: 1,
        },
        &[&y_plane, &uv_plane],
    )?;
    print_frames(&subscriber)?;

    // 3. Fill in place: a synthetic 320x180 gradient.
    let (w, h) = (320usize, 180usize);
    let mut sample = publisher.loan_slice(w * h)?;
    *sample.header_mut() = FrameHeader {
        seq: 2,
        width: w as u32,
        height: h as u32,
        format: 0,
    };
    for (i, px) in sample.payload_mut().iter_mut().enumerate() {
        *px = ((i % w) * 255 / w) as u8;
    }
    sample.send()?;
    print_frames(&subscriber)?;

    // 4. Larger than the limit: rejected, nothing is sent.
    let too_big = vec![0u8; NV12_MAX + 1];
    match publisher.publish_slice(&FrameHeader::default(), &too_big) {
        Err(err @ PubSubError::SliceTooLarge { .. }) => info!("rejected as expected: {err}"),
        other => info!("unexpected result: {other:?}"),
    }

    info!("=== Example finished ===");
    Ok(())
}

fn print_frames(subscriber: &SliceSubscriber<u8, FrameHeader>) -> Result<(), TurbineError> {
    while let Some(frame) = subscriber.receive()? {
        let h = frame.header();
        info!(
            "frame #{}: {}x{} format {} -> {} bytes, first byte {:#04x}",
            h.seq,
            h.width,
            h.height,
            h.format,
            frame.payload().len(),
            frame.first().copied().unwrap_or_default(),
        );
    }
    Ok(())
}
