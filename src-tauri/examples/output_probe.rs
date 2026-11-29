//! Read-only device diagnostic: opens the real output, renders silence, touches no library.
use sonora_lib::audio::output;
use std::{sync::mpsc::channel, time::Duration};

fn main() {
    std::thread::spawn(probe)
        .join()
        .expect("Output thread panicked");
}
fn probe() {
    let _apartment = output::OutputApartment::enter();
    let exclusive = std::env::args().any(|arg| arg == "--exclusive");
    println!("Available outputs: {:?}", output::list_devices());
    let names = output::list_devices();
    assert!(!names.is_empty(), "No outputs available");
    // Exercise enumeration, explicit selection, and reopening on the engine's thread model.
    for preferred in std::iter::once(None)
        .chain(names.iter().map(|n| Some(n.as_str())))
        .chain(names.iter().map(|n| Some(n.as_str())))
    {
        let (device, name) = output::resolve_device(preferred).expect("No usable system output");
        println!("Resolved system output: {name}");
        let (errors, error_rx) = channel();
        let (callback_tx, callback_rx) = channel();
        let handle = output::open_render_stream(
            &device,
            &name,
            exclusive,
            move |data| {
                data.fill(0.0);
                let _ = callback_tx.send(data.len());
            },
            errors,
        )
        .expect("Failed to open actual output");
        for _ in 0..3 {
            let samples = callback_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("Output callback did not run");
            assert!(samples > 0);
        }
        assert!(error_rx.try_recv().is_err());
        if exclusive {
            let (errors, _) = channel();
            assert!(
                output::open_render_stream(&device, &name, true, |data| data.fill(0.), errors)
                    .is_err(),
                "Second exclusive client unexpectedly opened"
            );
            println!(
                "Confirmed: second exclusive client rejected while first client owns endpoint"
            );
        }
        drop(handle);
    }
    println!(
        "OUTPUT PROBE OK: mode={}, real device opened and delivered three silent callbacks",
        if exclusive {
            "wasapi-exclusive"
        } else {
            "shared"
        }
    );
}
