//! cargo run --offline --example audio_diagnose -- INPUT NEW_OUTPUT_DIRECTORY
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        eprintln!("Usage: audio_diagnose INPUT NEW_OUTPUT_DIRECTORY");
        std::process::exit(2);
    }
    match sonora_lib::audio::diagnostics::export(
        std::path::Path::new(&args[0]),
        std::path::Path::new(&args[1]),
        None,
    ) {
        Ok(report) => println!("{}", serde_json::to_string_pretty(&report).unwrap()),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
