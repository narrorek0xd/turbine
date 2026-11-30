//! `Publisher::loan()` initializes large payloads in place, without a stack temporary.

use std::fmt;
use std::thread;
use turbine::prelude::*;

const SMALL_STACK: usize = 1024 * 1024;

const BIG: usize = 8 << 20;

#[derive(PlacementDefault, ZeroCopySend)]
#[repr(C)]
struct Big {
    data: [u8; BIG],
}

/// Required by `create_publisher`'s bounds, never called on the `loan()` path.
impl Default for Big {
    fn default() -> Self {
        panic!("Big::default() must not be called: it would build 8 MB on the stack")
    }
}

impl fmt::Debug for Big {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Big").finish_non_exhaustive()
    }
}

#[test]
fn loan_8mb_struct_on_1mb_stack() {
    // iceoryx ports are not `Send`, so the ports live on the small-stack thread.
    // 1 MB is about the least iceoryx2 node and port creation needs in debug
    // builds; an 8 MB payload built on the stack would overflow it 8 times over.
    thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(|| {
            let ctx = TurbineContext::builder("big_loan")
                .namespace(format!("loan{}", std::process::id()))
                .build()
                .unwrap();
            let qos = Qos::large_payload().max_subscribers(1);
            let publisher = ctx.create_publisher::<Big>("big", qos).unwrap();
            let subscriber = ctx.create_subscriber::<Big>("big", qos).unwrap();

            let mut sample = publisher.loan().unwrap();
            assert_eq!(sample.data[0], 0, "placement default zeroes the payload");
            assert_eq!(sample.data[BIG - 1], 0);
            sample.data[0] = 1;
            sample.data[BIG - 1] = 2;
            sample.send().unwrap();

            let sample = subscriber.receive().unwrap().unwrap();
            assert_eq!((sample.data[0], sample.data[BIG - 1]), (1, 2));
        })
        .unwrap()
        .join()
        .unwrap();
}
