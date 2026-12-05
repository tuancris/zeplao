use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BUNDLE_ID: &str = "io.github.tuancris.zeplao";

pub(crate) struct UpdateStage {
    app: PathBuf,
    directory: tempfile::TempDir,
}

impl UpdateStage {
    pub(crate) fn current() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let app = exe.ancestors().nth(3).ok_or("Không tìm thấy ZepLao.app")?;
        Self::new(app)
    }

    fn new(app: &Path) -> Result<Self, String> {
        let parent = app.parent().ok_or("Không tìm thấy thư mục ứng dụng")?;
        let plist = app.join("Contents/Info.plist");
        if app.extension().and_then(|ext| ext.to_str()) != Some("app")
            || plist_string(&plist, "CFBundleIdentifier")? != BUNDLE_ID
        {
            return Err("Hãy mở ZepLao.app đã cài trong Applications để cập nhật.".into());
        }
        let directory = tempfile::Builder::new()
            .prefix(".zeplao-update-")
            .tempdir_in(parent)
            .map_err(|e| format!("Không thể ghi vào thư mục cài ZepLao: {e}"))?;
        Ok(Self {
            app: app.to_owned(),
            directory,
        })
    }

    pub(crate) fn image_path(&self) -> PathBuf {
        self.directory.path().join("update.dmg")
    }

    pub(crate) fn install(self, version: &str) -> Result<(), String> {
        let mut args: Vec<_> = std::env::args_os()
            .skip(1)
            .filter(|arg| arg != "--after-update")
            .collect();
        args.push("--after-update".into());
        self.install_with(version, |app| {
            Command::new(app.join("Contents/MacOS/ZepLao"))
                .args(args)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Không thể mở lại ZepLao: {e}"))
        })
    }

    fn install_with(
        self,
        version: &str,
        launch: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<(), String> {
        let mount = self.directory.path().join("volume");
        let replacement = self.directory.path().join("replacement.app");
        let backup = self.directory.path().join("previous.app");
        fs::create_dir(&mount).map_err(|e| e.to_string())?;
        run(Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-readonly",
                "-nobrowse",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(self.image_path()))?;
        let staged = (|| {
            let source = mount.join("ZepLao.app");
            let plist = source.join("Contents/Info.plist");
            if source.is_symlink()
                || plist_string(&plist, "CFBundleIdentifier")? != BUNDLE_ID
                || plist_string(&plist, "CFBundleShortVersionString")? != version
                || plist_string(&plist, "CFBundleExecutable")? != "ZepLao"
            {
                return Err("DMG không chứa đúng ứng dụng và phiên bản ZepLao.".into());
            }
            run(Command::new("/usr/bin/ditto")
                .arg(&source)
                .arg(&replacement))?;
            run(Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&replacement))
        })();
        if let Err(error) = run(Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount)) {
            let _ = self.directory.keep();
            return Err(error);
        }
        staged?;

        fs::rename(&self.app, &backup)
            .map_err(|e| format!("Không thể lưu bản ZepLao hiện tại: {e}"))?;
        let swapped = fs::rename(&replacement, &self.app).map_err(|e| e.to_string());
        let installed = swapped.is_ok();
        if let Err(error) = swapped.and_then(|_| launch(&self.app)) {
            let restored = (|| {
                if installed {
                    fs::rename(&self.app, &replacement)?;
                }
                fs::rename(&backup, &self.app)
            })();
            if let Err(restore_error) = restored {
                let directory = self.directory.keep();
                return Err(format!(
                    "{error}. Không thể khôi phục: {restore_error}. Bản cũ ở {}",
                    directory.display()
                ));
            }
            return Err(error);
        }
        Ok(())
    }
}

fn plist_string(plist: &Path, key: &str) -> Result<String, String> {
    let output = run_output(
        Command::new("/usr/libexec/PlistBuddy")
            .arg("-c")
            .arg(format!("Print :{key}"))
            .arg(plist),
    )?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn run(command: &mut Command) -> Result<(), String> {
    run_output(command).map(|_| ())
}

fn run_output(command: &mut Command) -> Result<std::process::Output, String> {
    let output = command.output().map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(format!(
            "{} ({}): {}",
            Path::new(command.get_program()).display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bundle(app: &Path, version: &str) {
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        let source = app.with_extension("c");
        fs::write(&source, "int main(void) { return 0; }").unwrap();
        run(Command::new("/usr/bin/cc")
            .arg(&source)
            .arg("-o")
            .arg(app.join("Contents/MacOS/ZepLao")))
        .unwrap();
        fs::remove_file(source).unwrap();
        fs::write(
            app.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
<key>CFBundleExecutable</key><string>ZepLao</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        run(Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(app))
        .unwrap();
    }

    #[test]
    fn installs_dmg_in_place_and_restores_bundle_on_launch_failure() {
        let temporary = tempfile::tempdir().unwrap();
        let installed = temporary.path().join("ZepLao QA.app");
        make_bundle(&installed, "1.0.0");
        let contents = temporary.path().join("dmg");
        make_bundle(&contents.join("ZepLao.app"), "2.0.0");
        let image = temporary.path().join("test.dmg");
        run(Command::new("/usr/bin/hdiutil")
            .args(["create", "-format", "UDZO", "-srcfolder"])
            .arg(&contents)
            .arg(&image))
        .unwrap();

        let stage_update = || {
            let stage = UpdateStage::new(&installed).unwrap();
            fs::copy(&image, stage.image_path()).unwrap();
            stage
        };
        let version = || {
            plist_string(
                &installed.join("Contents/Info.plist"),
                "CFBundleShortVersionString",
            )
            .unwrap()
        };

        assert!(stage_update()
            .install_with("3.0.0", |_| panic!("wrong version must never launch"))
            .is_err());
        assert_eq!(version(), "1.0.0");
        assert!(stage_update()
            .install_with("2.0.0", |_| Err("simulated launch failure".into()))
            .is_err());
        assert_eq!(version(), "1.0.0");
        stage_update()
            .install_with("2.0.0", |app| {
                assert_eq!(app, installed);
                assert_eq!(version(), "2.0.0");
                run(&mut Command::new(app.join("Contents/MacOS/ZepLao")))
            })
            .unwrap();
        assert_eq!(version(), "2.0.0");
    }
}
