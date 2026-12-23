use std::{env, fs};

fn main() {
    const PUBLIC_CONFIG: &str = "../../supabase/.env.local";
    println!("cargo:rerun-if-changed={PUBLIC_CONFIG}");
    let local = fs::read_to_string(PUBLIC_CONFIG).unwrap_or_default();
    for name in ["SUPABASE_URL", "SUPABASE_PUBLISHABLE_KEY"] {
        let env_name = format!("N4TSUCLIP_{name}");
        let file_name = format!("NEXT_PUBLIC_{name}");
        println!("cargo:rerun-if-env-changed={env_name}");
        let value = env::var(&env_name)
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| {
                local.lines().find_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    (key.trim() == file_name).then(|| value.trim().to_owned())
                })
            });
        if let Some(value) =
            value.filter(|value| !value.is_empty() && !value.contains(['\r', '\n']))
        {
            println!("cargo:rustc-env={env_name}={value}");
        }
    }
    // The release workflow passes GIPHY's key from a repository secret. It never enters the source.
    println!("cargo:rerun-if-env-changed=N4TSUCLIP_GIPHY_KEY");
}
