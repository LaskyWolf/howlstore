use cxx_qt_build::{CppFile, CxxQtBuilder, MocArguments, QmlModule};

/// pkg-config's flags for the polkit-qt6 agent library, which HowlStore's own password agent uses.
fn polkit_flags(kind: &str) -> Vec<String> {
    let out = std::process::Command::new("pkg-config")
        .args([kind, "polkit-qt6-agent-1", "polkit-qt6-core-1"])
        .output()
        .expect("pkg-config is needed to find polkit-qt6");
    assert!(out.status.success(), "polkit-qt6 not found: install polkit-qt6 (Arch), polkit-qt6-1-devel (Fedora) or libpolkit-qt6-1-dev (Debian)");
    String::from_utf8_lossy(&out.stdout).split_whitespace().map(str::to_string).collect()
}

fn main() {
    let qml: Vec<String> = std::fs::read_dir("qml")
        .expect("qml folder")
        .map(|entry| format!("qml/{}", entry.expect("qml entry").file_name().to_string_lossy()))
        .filter(|name| name.ends_with(".qml"))
        .collect();
    for file in &qml {
        println!("cargo:rerun-if-changed={file}");
    }
    let includes: Vec<String> = polkit_flags("--cflags-only-I").iter().map(|f| f.trim_start_matches("-I").to_string()).collect();
    for lib in polkit_flags("--libs-only-l") {
        println!("cargo:rustc-link-lib={}", lib.trim_start_matches("-l"));
    }
    let builder = CxxQtBuilder::new_qml_module(QmlModule::new("org.howlstore.app").qml_files(qml))
        .qt_module("Widgets")
        .qt_module("Quick")
        .qt_module("DBus")
        .files(["src/store.rs", "src/catalog.rs", "src/updates.rs", "src/news.rs", "src/aur.rs", "src/shell.rs", "src/dialogs.rs", "src/system_info.rs"])
        .include_dir("cpp")
        .cpp_file("cpp/shell.cpp")
        .cpp_file(CppFile::from("cpp/agent.h").moc_arguments(MocArguments::default().include_paths(&includes)))
        .cpp_file("cpp/agent.cpp");
    // SAFETY: only adds include folders
    unsafe {
        builder.cc_builder(|cc| {
            cc.includes(&includes);
        })
    }
    .build();
}
