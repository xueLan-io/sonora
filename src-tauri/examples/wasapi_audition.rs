//! Explicit, non-silent transport comparisons. No database or user profile.
//! Without --play this only prints usage. Refuses while Sonora.exe is running.
use sonora_lib::audio::{
    output::{self, ExclusiveOptions},
    pcm_format::{pack, PcmFormat},
    pipeline::TrackPipeline,
};
use std::{
    path::PathBuf,
    sync::mpsc::channel,
    time::{Duration, Instant},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(index) = args.iter().position(|arg| arg == "--offline") {
        let root = PathBuf::from(
            args.get(index + 1)
                .ok_or("--offline requires a new absolute directory")?,
        );
        if !root.is_absolute() || root.exists() {
            return Err("offline directory must be new and absolute".into());
        }
        std::fs::create_dir_all(&root)?;
        let samples: Vec<f32> = (0..48000)
            .flat_map(|frame| {
                [997., 1301.].map(|frequency| {
                    (std::f64::consts::TAU * frequency * frame as f64 / 48000.).sin() as f32 * 0.25
                })
            })
            .collect();
        std::fs::write(
            root.join("source.f32le"),
            samples
                .iter()
                .flat_map(|s| s.to_le_bytes())
                .collect::<Vec<_>>(),
        )?;
        let mut formats = Vec::new();
        for format in [
            PcmFormat::pcm(16, 16, false),
            PcmFormat::pcm(24, 24, false),
            PcmFormat::pcm(32, 24, true),
            PcmFormat::pcm(32, 32, false),
            PcmFormat {
                float: true,
                container_bits: 32,
                valid_bits: 32,
                extensible: false,
            },
        ] {
            let mut buffer = vec![0; samples.len() * format.block_align() / 2];
            pack(&samples, &mut buffer, format);
            let file = format!(
                "{}-{}-{}.raw",
                if format.float { "float" } else { "pcm" },
                format.valid_bits,
                format.container_bits
            );
            std::fs::write(root.join(&file), buffer)?;
            let mut row = format.description();
            row["file"] = file.into();
            formats.push(row);
        }
        std::fs::write(
            root.join("formats.json"),
            serde_json::to_vec_pretty(&formats)?,
        )?;
        println!(
            "Offline samples written; no device opened: {}",
            root.display()
        );
        return Ok(());
    }
    if !args.iter().any(|arg| arg == "--play") {
        println!("No device opened. Usage: wasapi_audition --offline NEW_ABSOLUTE_DIRECTORY; or --play --case A|B|C|D|E|candidate --seconds 10 --report ABSOLUTE.json [--source ABSOLUTE_AUDIO --start-ms 0]");
        return Ok(());
    }
    let value = |key: &str| {
        args.iter()
            .position(|a| a == key)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let case = value("--case").unwrap_or_else(|| "candidate".into());
    let seconds: u32 = value("--seconds").unwrap_or_else(|| "10".into()).parse()?;
    if !(1..=60).contains(&seconds) {
        return Err("seconds must be between 1 and 60".into());
    }
    let report = PathBuf::from(value("--report").ok_or("--report is required")?);
    if !report.is_absolute() || report.exists() {
        return Err("report must be a new absolute path".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let processes = std::process::Command::new("powershell.exe")
            .creation_flags(0x08000000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "@(Get-Process Sonora -ErrorAction SilentlyContinue).Count",
            ])
            .output()?;
        if !processes.status.success() || String::from_utf8(processes.stdout)?.trim() != "0" {
            return Err(
                "Sonora is running. Exit the player normally before device comparisons.".into(),
            );
        }
    }
    let _apartment = output::OutputApartment::enter();
    let (device, name) = output::resolve_device(None).ok_or("no default output device")?;
    let options = match case.as_str() {
        "A" => ExclusiveOptions {
            mmcss: false,
            period_ms: 10,
            format: Some(PcmFormat::pcm(24, 24, false)),
            ..ExclusiveOptions::default()
        },
        "B" => ExclusiveOptions {
            mmcss: true,
            period_ms: 10,
            format: Some(PcmFormat::pcm(24, 24, false)),
            ..ExclusiveOptions::default()
        },
        "C" => ExclusiveOptions {
            mmcss: true,
            period_ms: 20,
            format: Some(PcmFormat::pcm(24, 24, false)),
            ..ExclusiveOptions::default()
        },
        "D" => ExclusiveOptions {
            mmcss: true,
            period_ms: 20,
            format: Some(PcmFormat::pcm(32, 24, true)),
            ..ExclusiveOptions::default()
        },
        "E" => ExclusiveOptions {
            mmcss: true,
            period_ms: 20,
            format: Some(PcmFormat::pcm(16, 16, false)),
            ..ExclusiveOptions::default()
        },
        "candidate" => ExclusiveOptions::default(),
        _ => return Err("unknown comparison case".into()),
    };
    let frames = seconds as usize * 48000;
    let source = value("--source");
    let mut samples = Vec::with_capacity(frames * 2);
    if let Some(path) = source.as_ref() {
        let mut pipeline = TrackPipeline::open(&PathBuf::from(path), 48000, 1.0)?;
        pipeline.seek_ms(value("--start-ms").unwrap_or_else(|| "0".into()).parse()?)?;
        while samples.len() < frames * 2 && !pipeline.is_drained() {
            let want = (frames - samples.len() / 2).min(8192);
            pipeline.pull(&mut samples, want)?;
        }
        for sample in &mut samples {
            *sample *= 0.05;
        }
    } else {
        for frame in 0..frames {
            for frequency in [997., 1301.] {
                samples.push(
                    (std::f64::consts::TAU * frequency * frame as f64 / 48000.).sin() as f32
                        * 0.0125,
                );
            }
        }
    }
    if samples.iter().all(|s| s.abs() < 1e-8) {
        return Err("test window contains no non-silent audio".into());
    }
    let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
    let sample_count = samples.len();
    let mut cursor = 0;
    let (errors, error_rx) = channel();
    let opened = output::open_exclusive_probe(
        &device,
        &name,
        move |data| {
            for target in data {
                *target = samples.get(cursor).copied().unwrap_or(0.);
                cursor += 1;
            }
        },
        errors,
        options,
    );
    let mut result = serde_json::json!({"case":case,"device":name,"source":source,"test_samples":sample_count,"test_peak":peak,
        "scope":"predecoded transport test; not the full player ring or speaker capture","listening_acceptance":"pending human listening"});
    match opened {
        Ok(handle) => {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(seconds as u64) {
                if let Ok(error) = error_rx.recv_timeout(Duration::from_millis(100)) {
                    result["runtime_error"] = error.message.into();
                    break;
                }
            }
            result["output"] = handle.stats.snapshot();
            drop(handle);
            let (errors, _) = channel();
            match output::open_render_stream(&device, &name, false, |data| data.fill(0.), errors) {
                Ok(shared) => {
                    result["shared_reopen"] = true.into();
                    drop(shared);
                }
                Err(error) => result["shared_reopen_error"] = error.into(),
            }
        }
        Err(error) => {
            result["open_error"] = error.into();
            result["output"] = output::diagnostics();
        }
    }
    if let Some(parent) = report.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&report, serde_json::to_vec_pretty(&result)?)?;
    println!("{}", report.display());
    Ok(())
}
