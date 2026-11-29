//! Opens only silent device streams; no music library or user settings touched.
use sonora_lib::audio::output;
use std::{sync::mpsc::channel, time::Duration};
fn main() {
    let _apartment = output::OutputApartment::enter();
    let (device, name) = output::resolve_device(None).expect("No audio endpoint");
    let (errors, received_errors) = channel();
    let (tx, rx) = channel();
    let handle = output::open_render_stream(
        &device,
        &name,
        true,
        move |data| {
            data.fill(0.);
            let _ = tx.send(data.len());
        },
        errors,
    )
    .expect("Exclusive open failed");
    for _ in 0..5 {
        assert!(
            rx.recv_timeout(Duration::from_secs(4))
                .expect("No exclusive callback")
                > 0
        );
    }
    assert!(received_errors.try_recv().is_err());
    let (errors, _) = channel();
    let blocked = output::open_render_stream(&device, &name, true, |data| data.fill(0.), errors);
    assert!(
        blocked.is_err(),
        "A second exclusive client must be rejected"
    );
    drop(handle);
    let (errors, _) = channel();
    let (tx, rx) = channel();
    let shared = output::open_render_stream(
        &device,
        &name,
        false,
        move |data| {
            data.fill(0.);
            let _ = tx.send(());
        },
        errors,
    )
    .expect("Shared reopen failed");
    rx.recv_timeout(Duration::from_secs(4))
        .expect("No shared callback after exclusive release");
    drop(shared);
    println!("EXCLUSIVE PROBE OK: {name}; exclusive callbacks, second client rejected, shared reopen verified");
}
