//! Slice publish/subscribe: variable-length `[T]` payloads with a typed header.

use std::thread;
use turbine::prelude::*;

const SMALL_STACK: usize = 1024 * 1024;

#[derive(Debug, Default, Clone, Copy, PartialEq, ZeroCopySend)]
#[repr(C)]
struct FrameHeader {
    seq: u64,
    width: u32,
    height: u32,
    format: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
struct Telemetry {
    seq: u64,
}

const NV12_1080P: usize = 1920 * 1080 * 3 / 2;
const NV12_720P: usize = 1280 * 720 * 3 / 2;
const NV12_360P: usize = 640 * 360 * 3 / 2;
const NV12_PREVIEW: usize = 320 * 180 * 3 / 2;

/// A context in a namespace unique to this test process and test, so parallel
/// tests and earlier runs never share an iceoryx service.
fn ctx(test: &str, node: &str) -> TurbineContext {
    ctx_ns(&format!("slice{}_{test}", std::process::id()), node)
}

fn ctx_ns(namespace: &str, node: &str) -> TurbineContext {
    TurbineContext::builder(node)
        .namespace(namespace)
        .build()
        .unwrap()
}

fn header(seq: u64, width: u32, height: u32) -> FrameHeader {
    FrameHeader {
        seq,
        width,
        height,
        format: 1,
    }
}

fn pattern(len: usize, salt: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31) ^ salt)
        .collect()
}

#[test]
fn publish_slice_round_trip_u8() {
    let c = ctx("rt_u8", "n");
    let qos = SliceQos::new(4096);
    let publisher = c
        .create_slice_publisher::<u8, FrameHeader>("cam", qos)
        .unwrap();
    let subscriber = c
        .create_slice_subscriber::<u8, FrameHeader>("cam", qos)
        .unwrap();
    assert_eq!(publisher.topic_name(), "cam");
    assert_eq!(subscriber.topic_name(), "cam");
    assert_eq!(publisher.max_len(), 4096);

    let data = pattern(4000, 7);
    let h = header(42, 64, 40);
    publisher.publish_slice(&h, &data).unwrap();

    assert!(subscriber.has_samples().unwrap());
    let sample = subscriber.receive().unwrap().unwrap();
    assert_eq!(*sample.header(), h);
    assert_eq!(sample.payload(), &data[..]);
    assert_eq!(&*sample, &data[..]); // Deref
    drop(sample);
    assert!(subscriber.receive().unwrap().is_none());
}

#[test]
fn publish_slice_round_trip_f32() {
    let c = ctx("rt_f32", "n");
    let qos = SliceQos::new(1000);
    let publisher = c.create_slice_publisher::<f32, u64>("cloud", qos).unwrap();
    let subscriber = c.create_slice_subscriber::<f32, u64>("cloud", qos).unwrap();

    let data: Vec<f32> = (0..999u32)
        .map(|i| f32::from_bits(0x3f80_0000 ^ i.wrapping_mul(2_654_435_761)))
        .collect();
    publisher.publish_slice(&0xdead_beef, &data).unwrap();

    let sample = subscriber.receive().unwrap().unwrap();
    assert_eq!(*sample.header(), 0xdead_beef);
    let got: Vec<u32> = sample.payload().iter().map(|f| f.to_bits()).collect();
    let want: Vec<u32> = data.iter().map(|f| f.to_bits()).collect();
    assert_eq!(got, want);
}

#[test]
fn publish_slice_parts_concatenates_in_order() {
    let c = ctx("parts", "n");
    let max = 1000;
    let qos = SliceQos::new(max);
    let publisher = c
        .create_slice_publisher::<u8, FrameHeader>("p", qos)
        .unwrap();
    let subscriber = c
        .create_slice_subscriber::<u8, FrameHeader>("p", qos)
        .unwrap();

    let a = pattern(300, 1);
    let b = pattern(200, 2);
    let d = pattern(500, 3);
    let cases: Vec<Vec<&[u8]>> = vec![
        vec![&a],
        vec![&a, &b],
        vec![&a, &b, &d[..100]],
        vec![&a, &[], &b],
        vec![&[], &[]],
        vec![&a, &b, &d], // exactly max_len
    ];

    for (seq, parts) in cases.iter().enumerate() {
        let h = header(seq as u64, 1, 1);
        publisher.publish_slice_parts(&h, parts).unwrap();
        let sample = subscriber.receive().unwrap().unwrap();
        assert_eq!(*sample.header(), h);
        assert_eq!(sample.payload(), &parts.concat()[..], "case {seq}");
    }
    assert_eq!(cases.last().unwrap().concat().len(), max);
}

#[test]
fn static_allocation_rejects_oversized_slice() {
    let c = ctx("too_large", "n");
    let publisher = c
        .create_slice_publisher::<u8, FrameHeader>("s", SliceQos::new(1024))
        .unwrap();
    let data = vec![0u8; 1025];
    let too_large = || PubSubError::SliceTooLarge {
        topic: "s".into(),
        requested: 1025,
        max: 1024,
    };

    assert_eq!(
        publisher.publish_slice(&FrameHeader::default(), &data),
        Err(too_large())
    );
    assert_eq!(
        publisher.publish_slice_parts(&FrameHeader::default(), &[&data[..1000], &data[1000..]]),
        Err(too_large())
    );
    assert_eq!(publisher.loan_slice(1025).unwrap_err(), too_large());
    assert_eq!(publisher.max_len(), 1024);
}

#[test]
fn power_of_two_allocation_grows() {
    let c = ctx("pow2", "n");
    let qos = SliceQos::new(1024).allocation(SliceAllocation::PowerOfTwo);
    let publisher = c
        .create_slice_publisher::<u8, FrameHeader>("g", qos)
        .unwrap();
    let subscriber = c
        .create_slice_subscriber::<u8, FrameHeader>("g", qos)
        .unwrap();
    assert_eq!(publisher.max_len(), 1024);

    let data = pattern(1025, 9);
    publisher.publish_slice(&header(1, 0, 0), &data).unwrap();
    assert!(publisher.max_len() >= 1025);

    let big = pattern(10_000, 4);
    publisher.publish_slice(&header(2, 0, 0), &big).unwrap();
    assert!(publisher.max_len() >= 10_000);

    let s1 = subscriber.receive().unwrap().unwrap();
    assert_eq!(s1.payload(), &data[..]);
    drop(s1);
    let s2 = subscriber.receive().unwrap().unwrap();
    assert_eq!(s2.payload(), &big[..]);
}

#[test]
fn varying_lengths_on_one_topic() {
    let c = ctx("varying", "n");
    let qos = SliceQos::new(NV12_720P);
    let publisher = c
        .create_slice_publisher::<u8, FrameHeader>("camera/frame/output", qos)
        .unwrap();
    let subscriber = c
        .create_slice_subscriber::<u8, FrameHeader>("camera/frame/output", qos)
        .unwrap();

    let f720 = pattern(NV12_720P, 1);
    let f360 = pattern(NV12_360P, 2);
    publisher
        .publish_slice(&header(0, 1280, 720), &f720)
        .unwrap();
    publisher
        .publish_slice(&header(1, 640, 360), &f360)
        .unwrap();

    let s = subscriber.receive().unwrap().unwrap();
    assert_eq!((s.header().width, s.len()), (1280, NV12_720P));
    assert_eq!(s.payload(), &f720[..]);
    drop(s);
    let s = subscriber.receive().unwrap().unwrap();
    assert_eq!((s.header().width, s.len()), (640, NV12_360P));
    assert_eq!(s.payload(), &f360[..]);
}

#[test]
fn loan_slice_is_zeroed_and_fills_in_place() {
    let c = ctx("loan", "n");
    let qos = SliceQos::new(256);
    let publisher = c
        .create_slice_publisher::<u16, FrameHeader>("l", qos)
        .unwrap();
    let subscriber = c
        .create_slice_subscriber::<u16, FrameHeader>("l", qos)
        .unwrap();

    let mut sample = publisher.loan_slice(100).unwrap();
    assert_eq!(*sample.header(), FrameHeader::default());
    assert!(sample.payload().iter().all(|&v| v == 0));
    sample.header_mut().seq = 5;
    for (i, v) in sample.payload_mut().iter_mut().enumerate() {
        *v = i as u16 * 3;
    }
    sample[0] = 999; // DerefMut
    sample.send().unwrap();

    let got = subscriber.receive().unwrap().unwrap();
    assert_eq!(got.header().seq, 5);
    assert_eq!(got.len(), 100);
    assert_eq!(got[0], 999);
    assert_eq!(got[99], 297);
}

#[test]
fn slice_publish_8mb_on_small_stack() {
    // iceoryx ports are not `Send`, so the ports live on the small-stack thread.
    // 1 MB is about the least iceoryx2 node and port creation needs in debug
    // builds; an 8 MB payload built on the stack would overflow it 8 times over.
    thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(|| {
            let c = ctx("stack", "n");
            let len = 8 << 20;
            let qos = SliceQos::new(len).base(Qos::large_payload().max_subscribers(1));
            let publisher = c
                .create_slice_publisher::<u8, FrameHeader>("big", qos)
                .unwrap();
            let subscriber = c
                .create_slice_subscriber::<u8, FrameHeader>("big", qos)
                .unwrap();

            let mut data = vec![0u8; len];
            data[0] = 1;
            data[len - 1] = 2;
            publisher.publish_slice(&header(1, 0, 0), &data).unwrap();
            let mut s = publisher.loan_slice(len).unwrap();
            s[len - 1] = 3;
            s.send().unwrap();

            let s = subscriber.receive().unwrap().unwrap();
            assert_eq!((s.len(), s[0], s[len - 1]), (len, 1, 2));
            drop(s);
            let s = subscriber.receive().unwrap().unwrap();
            assert_eq!((s.len(), s[0], s[len - 1]), (len, 0, 3));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn max_loaned_samples_limits_outstanding_loans() {
    let c = ctx("loans", "n");
    let publisher = c
        .create_slice_publisher::<u8, FrameHeader>("m", SliceQos::new(64).max_loaned_samples(2))
        .unwrap();

    let a = publisher.loan_slice(10).unwrap();
    let b = publisher.loan_slice(10).unwrap();
    match publisher.loan_slice(10) {
        Err(PubSubError::LoanFailed { topic, .. }) => assert_eq!(topic, "m"),
        other => panic!("expected LoanFailed, got {other:?}"),
    }
    drop(a);
    let _c = publisher.loan_slice(10).unwrap();
    drop(b);
}

#[test]
fn backpressure_drops_oldest_queued_samples() {
    let c = ctx("backpressure", "n");
    // Qos::large_payload(): queue_capacity = 2, max_borrowed_samples = 2
    let qos = SliceQos::new(16);
    let publisher = c
        .create_slice_publisher::<u8, FrameHeader>("b", qos)
        .unwrap();
    let subscriber = c
        .create_slice_subscriber::<u8, FrameHeader>("b", qos)
        .unwrap();

    let send = |seq: u64| publisher.publish_slice(&header(seq, 0, 0), &[seq as u8; 4]);
    send(1).unwrap();
    send(2).unwrap();
    let held1 = subscriber.receive().unwrap().unwrap();
    let held2 = subscriber.receive().unwrap().unwrap();
    assert_eq!((held1.header().seq, held2.header().seq), (1, 2));

    // The subscriber holds max_borrowed_samples; the publisher keeps going.
    for seq in 3..=10 {
        send(seq).unwrap();
    }
    drop(held1);
    drop(held2);

    let mut seqs = Vec::new();
    while let Some(s) = subscriber.receive().unwrap() {
        assert_eq!(s.payload(), &[s.header().seq as u8; 4]);
        seqs.push(s.header().seq);
    }
    assert_eq!(
        seqs,
        vec![9, 10],
        "only the newest queue_capacity samples remain"
    );
}

#[test]
fn typed_and_slice_topics_are_incompatible() {
    let c = ctx("mismatch", "n");
    let _typed = c
        .create_publisher::<Telemetry>("a", Qos::large_payload())
        .unwrap();
    match c.create_slice_subscriber::<u8, FrameHeader>("a", SliceQos::new(16)) {
        Err(TurbineError::PubSub(PubSubError::ServiceCreationFailed { topic, details })) => {
            assert_eq!(topic, "a");
            assert!(!details.is_empty());
        }
        Err(other) => panic!("expected ServiceCreationFailed, got {other:?}"),
        Ok(_) => panic!("expected ServiceCreationFailed, got a subscriber"),
    }
    // Same for a slice topic opened with another element or header type.
    let _slices = c
        .create_slice_publisher::<u8, FrameHeader>("b", SliceQos::new(16))
        .unwrap();
    assert!(matches!(
        c.create_slice_subscriber::<u16, FrameHeader>("b", SliceQos::new(16)),
        Err(TurbineError::PubSub(
            PubSubError::ServiceCreationFailed { .. }
        ))
    ));
    assert!(matches!(
        c.create_slice_subscriber::<u8, u64>("b", SliceQos::new(16)),
        Err(TurbineError::PubSub(
            PubSubError::ServiceCreationFailed { .. }
        ))
    ));
}

#[test]
fn large_payload_qos_allows_one_publisher() {
    let c = ctx("one_owner", "n");
    let _first = c
        .create_slice_publisher::<u8, FrameHeader>("owned", SliceQos::new(16))
        .unwrap();
    assert!(matches!(
        c.create_slice_publisher::<u8, FrameHeader>("owned", SliceQos::new(16)),
        Err(TurbineError::PubSub(
            PubSubError::PublisherCreationFailed { .. }
        ))
    ));
}

#[test]
fn namespaces_isolate_slice_topics() {
    let pid = std::process::id();
    let a = ctx_ns(&format!("slice{pid}_ns_a"), "a");
    let b = ctx_ns(&format!("slice{pid}_ns_b"), "b");
    let qos = SliceQos::new(16);

    let pub_a = a
        .create_slice_publisher::<u8, FrameHeader>("t", qos)
        .unwrap();
    let sub_a = a
        .create_slice_subscriber::<u8, FrameHeader>("t", qos)
        .unwrap();
    let sub_b = b
        .create_slice_subscriber::<u8, FrameHeader>("t", qos)
        .unwrap();

    pub_a.publish_slice(&header(1, 0, 0), &[1, 2, 3]).unwrap();
    assert_eq!(sub_a.receive().unwrap().unwrap().payload(), &[1, 2, 3]);
    assert!(sub_b.receive().unwrap().is_none());
}

// --- several slice topics of different sizes in one node ---

struct CameraNode {
    output: SlicePublisher<u8, FrameHeader>,
    preview: SlicePublisher<u8, FrameHeader>,
    seq: u64,
}

impl TurbineNode for CameraNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        Ok(Self {
            output: context
                .create_slice_publisher("camera/frame/output", SliceQos::new(NV12_1080P))?,
            preview: context
                .create_slice_publisher("camera/frame/preview", SliceQos::new(NV12_PREVIEW))?,
            seq: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        let y = vec![self.seq as u8; 1920 * 1080];
        let uv = vec![0x80u8; 1920 * 1080 / 2];
        self.output
            .publish_slice_parts(&header(self.seq, 1920, 1080), &[&y, &uv])?;
        let preview = vec![self.seq as u8; NV12_PREVIEW];
        self.preview
            .publish_slice(&header(self.seq, 320, 180), &preview)?;
        self.seq += 1;
        Ok(())
    }
}

#[test]
fn two_slice_topics_of_different_sizes_in_one_node() {
    let ns = format!("slice{}_multi", std::process::id());
    let mut camera = CameraNode::new(ctx_ns(&ns, "camera")).unwrap();
    assert_eq!(camera.output.max_len(), NV12_1080P);
    assert_eq!(camera.preview.max_len(), NV12_PREVIEW);

    // Subscribers may use a smaller initial_max_len: the publisher sets the limit.
    let viewer = ctx_ns(&ns, "viewer");
    let out = viewer
        .create_slice_subscriber::<u8, FrameHeader>("camera/frame/output", SliceQos::new(1))
        .unwrap();
    let prev = viewer
        .create_slice_subscriber::<u8, FrameHeader>("camera/frame/preview", SliceQos::new(1))
        .unwrap();

    TurbineRuntime::spin_once(&mut camera).unwrap();

    let o = out.receive().unwrap().unwrap();
    assert_eq!((o.header().width, o.header().height), (1920, 1080));
    assert_eq!(o.len(), NV12_1080P);
    assert_eq!(o[1920 * 1080], 0x80);
    assert!(out.receive().unwrap().is_none());

    let p = prev.receive().unwrap().unwrap();
    assert_eq!((p.header().width, p.header().height), (320, 180));
    assert_eq!(p.len(), NV12_PREVIEW);
    assert!(prev.receive().unwrap().is_none());
}

#[test]
fn multi_segment_topic_names_are_distinct() {
    let c = ctx("names", "n");
    let qos = SliceQos::new(16);
    let a = c
        .create_slice_publisher::<u8, FrameHeader>("camera/frame/output", qos)
        .unwrap();
    let b = c
        .create_slice_publisher::<u8, FrameHeader>("camera/frame/preview", qos)
        .unwrap();
    let sub_b = c
        .create_slice_subscriber::<u8, FrameHeader>("camera/frame/preview", qos)
        .unwrap();
    a.publish_slice(&header(1, 0, 0), &[1]).unwrap();
    b.publish_slice(&header(2, 0, 0), &[2]).unwrap();
    let s = sub_b.receive().unwrap().unwrap();
    assert_eq!(s.header().seq, 2);
    assert!(sub_b.receive().unwrap().is_none());
}
