use std::{env, fs, path::PathBuf};

use base64::{Engine as _, engine::general_purpose};

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is unavailable"));
    let profile_dir = out_dir
        .ancestors()
        .nth(3)
        .expect("unexpected Cargo OUT_DIR layout");
    let config_path = profile_dir.join("config.json");

    println!("cargo:rerun-if-changed={}", config_path.display());
    if config_path.exists() {
        return;
    }

    let mut key = [0_u8; 32];
    getrandom::fill(&mut key).expect("failed to generate UDP app key");
    let key = general_purpose::URL_SAFE_NO_PAD.encode(key);
    let config = format!(
        "{{\n  \"udp\": {{\n    \"enabled\": true,\n    \"app_key\": \"base64url:{key}\"\n  }}\n}}\n"
    );
    fs::create_dir_all(profile_dir).expect("failed to create Cargo profile directory");
    fs::write(&config_path, config).expect("failed to write config.json beside executable");
}
