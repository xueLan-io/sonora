#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--apply-update") {
        let result = args
            .get(2)
            .ok_or_else(|| "缺少更新任务".to_owned())
            .and_then(|p| sonora_lib::local_update::helper(std::path::Path::new(p)));
        if result.is_err() {
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).is_some_and(|a| a == "--release-profile") {
        if args.len() != 4 && args.len() != 5 {
            std::process::exit(2);
        }
        let result = sonora_lib::release_profile::run(
            std::path::Path::new(&args[2]),
            std::path::Path::new(&args[3]),
            args.get(4).map(std::path::Path::new),
        );
        if result.is_err() {
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).is_some_and(|a| a == "--tidy") {
        // 用法: Sonora.exe --tidy <data_dir> <目录1;目录2> [--execute]
        // 应用必须已关闭（资料库独占锁）；GUI 子系统下请重定向 stdout。
        if let Err(error) = sonora_lib::library::tidy::run_cli(&args[2..]) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).is_some_and(|a| a == "--purge-associations") {
        sonora_lib::purge_associations();
        return;
    }
    if args.get(1).is_some_and(|a| a == "--register-associations") {
        if !sonora_lib::register_associations() {
            std::process::exit(1);
        }
        return;
    }
    sonora_lib::run()
}
