//! Source checks for the actual example behaviors; this is not another runtime.
use std::{error::Error, path::{Path, PathBuf}};

#[allow(dead_code)]
#[path = "../../behaviors/login.rs"]
mod login;
#[allow(dead_code)]
#[path = "../../behaviors/lobby.rs"]
mod lobby;
#[allow(dead_code)]
#[path = "../../behaviors/workspace.rs"]
mod workspace;
#[allow(dead_code)]
#[path = "../../behaviors/pointer.rs"]
mod pointer;

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next().unwrap_or_else(|| "check".into());
    if arguments.next().is_some() { return Err("usage: conductor-multiplayer-tools [check|compile|usd]".into()); }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().canonicalize()?;
    check(&root)?;
    match command.as_str() {
        "check" => {}
        "compile" => compile(&root)?,
        "usd" => {
            #[cfg(feature = "usd")]
            check_usd(&root)?;
            #[cfg(not(feature = "usd"))]
            return Err("USD validation requires --features usd and the native OpenUSD environment".into());
        }
        _ => return Err("usage: conductor-multiplayer-tools [check|compile|usd]".into()),
    }
    Ok(())
}

fn check(root: &Path) -> Result<(), Box<dyn Error>> {
    let project = idtx_project::IdtxProject::load(root.join("project.toml"))?;
    assert_eq!(project.levels_abs().len(), 3, "login, lobby and workspace must all be registered");
    for level in project.levels_abs() {
        if !level.is_file() { return Err(format!("missing registered level: {}", level.display()).into()); }
    }
    let network = &project.manifest().network;
    assert!(network.allow);
    assert_eq!(network.auth_origins, ["http://localhost:8080"]);
    assert_eq!(network.private_hosts, ["localhost"]);
    idtx_behavior::InputMap::parse(&std::fs::read_to_string(root.join("input_map.toml"))?)?;
    println!("Manifest, level registry, exact-origin network policy and desktop input map: OK");
    Ok(())
}

fn compile(root: &Path) -> Result<(), Box<dyn Error>> {
    let sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../crates/idtx-behavior-sdk").canonicalize()?;
    for name in ["login", "lobby", "workspace", "pointer"] {
        let mut options = idtx_behavior_build::BuildOptions::new(root.join("build/behaviors"), &sdk);
        options.name = Some(format!("conductor_{name}"));
        let output = idtx_behavior_build::build_behavior(&root.join(format!("behaviors/{name}.rs")), &options)?;
        println!("Compiled {} (cached: {})", output.wasm_path.display(), output.cache_hit);
    }
    println!("Compilation checks only. Conductor stamps the modules into preview/cooked assemblies.");
    Ok(())
}

#[cfg(feature = "usd")]
fn check_usd(root: &Path) -> Result<(), Box<dyn Error>> {
    idtx_usd_extension::install()?;
    for level in ["login", "lobby", "workspace"] {
        let path = root.join(format!("levels/{level}.usda"));
        assert_eq!(idtx_usd::read_stage_kind(&path)?.stage_kind, "level");
        let stage = idtx_usd::StageService::open(&path)?;
        for prim_path in ["/World/Spawn", "/World/Pointer", "/World/Console", "/World/LocalFloor"] {
            assert!(stage.prim_at_path(prim_path).is_some(), "{level}: missing {prim_path}");
        }
        let console = stage.prim_at_path("/World/Console").unwrap();
        assert!(stage.prim_has_api(console, "IdtxBehaviorAPI")?);
        if level == "workspace" {
            assert!(stage.prim_at_path("/World/Shared").is_some());
        }
        println!("OpenUSD composition and local behavior attachment: {level} OK");
    }
    Ok(())
}
