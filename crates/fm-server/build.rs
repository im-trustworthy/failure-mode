use std::fs;
use std::path::Path;

const PLACEHOLDER: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <title>FailureMode</title>
  </head>
  <body>
    <h1>Dashboard not built</h1>
    <p>This binary was compiled without the dashboard. The API on this port works.</p>
    <p>To include the dashboard, run <code>npm ci &amp;&amp; npm run build</code> in <code>web/</code>, then rebuild.</p>
  </body>
</html>
"#;

/// The dashboard is embedded from `web/dist`, which is a build output and not in the repository.
/// Without it the embed derive fails to compile, so a missing bundle gets a placeholder page.
fn main() {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    println!("cargo:rerun-if-changed={}", dist.display());

    if dist.join("index.html").exists() {
        return;
    }
    if fs::create_dir_all(&dist).is_ok() && fs::write(dist.join("index.html"), PLACEHOLDER).is_ok()
    {
        println!(
            "cargo:warning=web/dist was missing, so the dashboard is a placeholder. Run `npm ci && npm run build` in web/ and rebuild to embed it."
        );
    }
}
