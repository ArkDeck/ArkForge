#![allow(dead_code)]

use arkforge_artifact::fixture;
use std::path::PathBuf;
use std::process::{Command, Output};

pub struct TempRuntime {
    pub root: PathBuf,
}

impl TempRuntime {
    pub fn new(prefix: &str, name: &str) -> Self {
        #[cfg(target_os = "macos")]
        let base = PathBuf::from("/private/tmp");
        #[cfg(not(target_os = "macos"))]
        let base = std::env::temp_dir();
        let root = base.join(format!(
            "arkforge-cli-{prefix}-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    pub fn firmware(&self) -> String {
        let input = self.root.join("firmware.tar.gz");
        std::fs::write(&input, fixture::dayu200_archive()).unwrap();
        input.to_str().unwrap().to_owned()
    }

    pub fn json(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_arkforge"))
            .arg("--runtime-dir")
            .arg(&self.root)
            .arg("--output")
            .arg("json")
            .arg("--no-auto-start")
            .args(arguments)
            .output()
            .expect("canonical arkforge CLI should start")
    }

    pub fn human(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_arkforge"))
            .arg("--runtime-dir")
            .arg(&self.root)
            .arg("--no-auto-start")
            .args(arguments)
            .output()
            .expect("canonical arkforge CLI should start")
    }
}

impl Drop for TempRuntime {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub fn runtime(prefix: &str, name: &str) -> TempRuntime {
    TempRuntime::new(prefix, name)
}

pub fn offline(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arkforge"))
        .args(arguments)
        .output()
        .expect("canonical arkforge CLI should start")
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

pub fn help(path: &[&str]) -> String {
    let mut arguments = vec!["help"];
    arguments.extend(path.iter().copied());
    arguments.extend(["--format", "json"]);
    let output = offline(&arguments);
    assert!(output.status.success(), "{output:?}");
    stdout(&output)
}
