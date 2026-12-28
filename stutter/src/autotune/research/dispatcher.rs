//! Pure planning for the unprivileged Steam compatibility-tool dispatcher. Steam invokes the
//! dispatcher with Proton-style arguments; this module decides, without touching the host, what
//! the real Proton invocation must be or why the launch is refused. The caller consumes the launch
//! ticket first and supplies the tool directory resolved from the verified inventory.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use super::launch_ticket::SteamVerb;

const CYBERPUNK_APP_ID: u32 = 1_091_500;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 4096;
/// Prefixes the campaign alone may control; Steam launch options or the ambient environment must
/// not smuggle in factors that the frozen arm does not declare.
/// Instrumentation is a factor too (Audit 36 section 8): an overlay or post-processing layer changes what is measured, so the
/// keys that enable or configure one, or force explicit Vulkan layers, are the campaign's alone. No arm declares any yet, so an
/// ambient one refuses the arm; Steam's own overlay and shader layers use their own keys and are not affected.
const CONTROLLED_PREFIXES: [&str; 11] = [
    "PROTON_",
    "WINE",
    "DXVK_",
    "VKD3D_",
    "MLFG_",
    "WAYLANDDRV_",
    "MANGOHUD",
    "VKBASALT",
    "MESA_",
    "RADV_",
    "AMD_VK_",
];
/// Audit 37 section 3: the Vulkan loader's layer discovery is part of the effective loader context too. A search path or
/// an allow list can bring in an explicit or implicit layer that no arm declared, and `LD_AUDIT` can inject a library as
/// `LD_PRELOAD` can; all are the campaign's alone.
const CONTROLLED_EXACT: [&str; 14] = [
    "LD_PRELOAD",
    "LD_AUDIT",
    "SteamDeck",
    "STEAM_COMPAT_MOUNTS",
    "ENABLE_VKBASALT",
    "VK_INSTANCE_LAYERS",
    "VK_LOADER_LAYERS_ENABLE",
    "VK_LOADER_LAYERS_ALLOW",
    "VK_LAYER_PATH",
    "VK_ADD_LAYER_PATH",
    "VK_IMPLICIT_LAYER_PATH",
    "VK_ADD_IMPLICIT_LAYER_PATH",
    "GL_SHADER_DISK_CACHE_PATH",
    "XDG_CACHE_HOME",
];
/// Controlled-set variables that Steam itself sets on launches, accepted only in the exact form Steam
/// produces: cache and crash-report locations as well-formed absolute paths, its container mounts as
/// absolute paths, and its overlay preload as nothing but `gameoverlayrenderer.so` libraries. Any
/// other value, and every other controlled key, is a smuggled setting.
fn steam_provided(key: &str, value: &str, steam_client_install_path: Option<&str>) -> bool {
    let well_formed = |path: &str| absolute_normal(Path::new(path));
    match key {
        "VK_LAYER_PATH" | "VK_ADD_LAYER_PATH" => {
            value == "/usr/lib/pressure-vessel/overrides/share/vulkan/explicit_layer.d"
        }
        "VK_IMPLICIT_LAYER_PATH" | "VK_ADD_IMPLICIT_LAYER_PATH" => {
            value == "/usr/lib/pressure-vessel/overrides/share/vulkan/implicit_layer.d"
        }
        "DXVK_STATE_CACHE_PATH" | "PROTON_CRASH_REPORT_DIR" => well_formed(value),
        "STEAM_COMPAT_MOUNTS" => !value.is_empty() && value.split(':').all(well_formed),
        "LD_PRELOAD" => {
            let Some(root) = steam_client_install_path.map(Path::new) else {
                return false;
            };
            well_formed(root.to_str().unwrap_or_default())
                && !value.is_empty()
                && value.split([':', ' ']).all(|library| {
                    let path = Path::new(library);
                    well_formed(library)
                        && (path == root.join("ubuntu12_32/gameoverlayrenderer.so")
                            || path == root.join("ubuntu12_64/gameoverlayrenderer.so"))
                })
        }
        _ => false,
    }
}

const AMBIENT_KEYS: [&str; 21] = [
    "SteamAppId",
    "SteamGameId",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LC_MESSAGES",
    "TERM",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_DESKTOP",
    "VK_LAYER_PATH",
    "VK_ADD_LAYER_PATH",
    "VK_IMPLICIT_LAYER_PATH",
    "VK_ADD_IMPLICIT_LAYER_PATH",
];

/// Every cache location a launch is given, and its directory under the arm's own cache root. The `STEAM_COMPAT_*`
/// ones replace Steam's, which point into the player's `steamapps/shadercache` where Proton removes and writes files.
const ARM_CACHES: [(&str, &str); 7] = [
    ("DXVK_SHADER_CACHE_PATH", "dxvk"),
    ("MESA_SHADER_CACHE_DIR", "mesa"),
    ("GL_SHADER_DISK_CACHE_PATH", "gl"),
    ("XDG_CACHE_HOME", "xdg"),
    ("STEAM_COMPAT_SHADER_PATH", "shader"),
    ("STEAM_COMPAT_MEDIA_PATH", "media"),
    ("STEAM_COMPAT_TRANSCODED_MEDIA_PATH", "transcoded"),
];
pub(super) const ARM_CACHE_DIRS: [&str; 7] =
    ["dxvk", "mesa", "gl", "xdg", "shader", "media", "transcoded"];

fn arm_cache_env(study_compat_data: &Path) -> anyhow::Result<BTreeMap<String, String>> {
    let arm = study_compat_data
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("study prefix has no arm identity"))?;
    anyhow::ensure!(
        study_compat_data
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "compatdata"),
        "study prefix is not under compatdata"
    );
    let study_root = study_compat_data
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| anyhow::anyhow!("study compatdata has no study root"))?;
    let root = study_root.join("cache").join(arm);
    ARM_CACHES
        .into_iter()
        .map(|(key, name)| {
            let path = root.join(name);
            let value = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("non-UTF8 study cache path"))?;
            anyhow::ensure!(absolute_normal(&path), "invalid study cache path");
            Ok((key.to_owned(), value.to_owned()))
        })
        .collect()
}

fn ambient_key_allowed(key: &str, value: &str) -> bool {
    key.starts_with("STEAM_COMPAT_")
        || AMBIENT_KEYS.contains(&key)
        || [
            "DBUS_SESSION_BUS_ADDRESS",
            "PULSE_SERVER",
            "PIPEWIRE_REMOTE",
            "ALSA_CONFIG_PATH",
            "XAUTHORITY",
        ]
        .contains(&key)
        || ([
            "ENABLE_VK_LAYER_VALVE_steam_overlay_1",
            "ENABLE_VK_LAYER_VALVE_steam_fossilize_1",
        ]
        .contains(&key)
            && value == "1")
}

/// The ambient environment as text. A variable that could reach the game or be judged as a setting must be valid
/// UTF-8; any other is left out, since the launch is given only the variables chosen here.
pub(crate) fn utf8_environment(
    variables: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> anyhow::Result<BTreeMap<String, String>> {
    let mut environment = BTreeMap::new();
    for (key, value) in variables {
        let Ok(key) = key.into_string() else {
            continue;
        };
        match value.into_string() {
            Ok(value) => {
                environment.insert(key, value);
            }
            Err(_) => anyhow::ensure!(
                !controlled(&key) && !ambient_key_allowed(&key, "1"),
                "environment variable {key} is not valid UTF-8"
            ),
        }
    }
    Ok(environment)
}

#[derive(Debug, PartialEq, Eq)]
pub struct DispatchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// Digest only of non-session values that can change the runtime or measurement condition.
    pub effective_env_sha256: String,
}

fn effective_env_sha256(env: &BTreeMap<String, String>) -> String {
    let relevant: BTreeMap<_, _> = env
        .iter()
        .filter(|(key, _)| {
            controlled(key)
                || key.starts_with("STEAM_COMPAT_")
                || matches!(
                    key.as_str(),
                    "SteamAppId"
                        | "SteamGameId"
                        | "ENABLE_VK_LAYER_VALVE_steam_overlay_1"
                        | "ENABLE_VK_LAYER_VALVE_steam_fossilize_1"
                )
        })
        .collect();
    stutter_core::hash::sha256_hex(&serde_json::to_vec(&relevant).unwrap_or_default())
}

pub(crate) fn controlled(key: &str) -> bool {
    CONTROLLED_EXACT.contains(&key)
        || CONTROLLED_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

fn absolute_normal(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|part| {
            matches!(
                part,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
}

/// Some Proton builds import `user_settings.py` from the arm's compat directory and run it. A study prefix never holds one,
/// so any entry of that name (a link included) refuses the arm without being opened or executed.
pub(super) fn ensure_no_prefix_settings_script(study_compat_data: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        super::prefix_identity::confined(study_compat_data),
        "the study prefix is reached through a link or an unreadable directory"
    );
    match std::fs::symlink_metadata(study_compat_data.join("user_settings.py")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => anyhow::bail!("the study prefix contains an undeclared user_settings.py"),
    }
}

/// `argv[0]` is Steam's view of the tool entry point and is never trusted. `arm_env` is the frozen
/// per-arm factor environment that the campaign applies; it replaces any ambient controlled keys.
pub fn plan_dispatch(
    argv: &[String],
    ambient_env: &BTreeMap<String, String>,
    verb_expected: SteamVerb,
    study_compat_data: &Path,
    tool_dir: &Path,
    arm_env: &BTreeMap<String, String>,
) -> anyhow::Result<DispatchPlan> {
    anyhow::ensure!(
        argv.len() >= 3 && argv.len() <= MAX_ARGS,
        "unexpected Steam dispatcher argument count"
    );
    anyhow::ensure!(
        argv.iter()
            .all(|arg| arg.len() <= MAX_ARG_BYTES && !arg.contains('\0')),
        "invalid Steam dispatcher argument"
    );
    let verb = SteamVerb::from_steam_argument(&argv[1])
        .ok_or_else(|| anyhow::anyhow!("unsupported Steam compatibility verb"))?;
    anyhow::ensure!(
        verb == verb_expected,
        "Steam verb differs from the launch ticket"
    );
    anyhow::ensure!(
        absolute_normal(tool_dir) && absolute_normal(study_compat_data),
        "invalid dispatcher path"
    );
    let app_id = |key: &str| {
        ambient_env
            .get(key)
            .and_then(|value| value.parse::<u32>().ok())
    };
    // `STEAM_COMPAT_APP_ID` is set for every verb, whereas the `run` verb (install scripts and
    // runtime preparation) carries no `SteamAppId`/`SteamGameId`. It is the authoritative identity,
    // and the other two must agree with it whenever Steam provides them.
    anyhow::ensure!(
        app_id("STEAM_COMPAT_APP_ID") == Some(CYBERPUNK_APP_ID)
            && ["SteamAppId", "SteamGameId"].iter().all(|key| {
                ambient_env.get(*key).is_none() || app_id(key) == Some(CYBERPUNK_APP_ID)
            }),
        "Steam did not launch Cyberpunk 2077"
    );
    // Steam always hands the tool the player's own per-game compatdata. That path must be present and
    // well formed, and is then discarded: the real Proton runs only in the isolated study prefix, so
    // the player's prefix is never opened by a research launch.
    anyhow::ensure!(
        ambient_env
            .get("STEAM_COMPAT_DATA_PATH")
            .is_some_and(|value| absolute_normal(Path::new(value))),
        "Steam did not provide its compatibility data path"
    );
    anyhow::ensure!(
        ambient_env
            .get("STEAM_COMPAT_CLIENT_INSTALL_PATH")
            .is_some_and(|value| absolute_normal(Path::new(value))),
        "missing Steam client install path"
    );
    let steam_client_install_path = ambient_env
        .get("STEAM_COMPAT_CLIENT_INSTALL_PATH")
        .map(String::as_str);
    let smuggled = ambient_env.iter().find(|(key, value)| {
        controlled(key) && !steam_provided(key, value, steam_client_install_path)
    });
    if let Some((key, _)) = smuggled {
        anyhow::bail!("ambient controlled setting {key} is not authorized for this arm");
    }
    anyhow::ensure!(
        arm_env
            .keys()
            .all(|key| controlled(key) && ARM_CACHES.iter().all(|(cache, _)| cache != key)),
        "arm environment contains a key outside the controlled set"
    );
    let mut env: BTreeMap<String, String> = ambient_env
        .iter()
        .filter(|(key, value)| ambient_key_allowed(key, value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    env.extend(arm_env.clone());
    env.extend(arm_cache_env(study_compat_data)?);
    env.insert(
        "STEAM_COMPAT_DATA_PATH".to_owned(),
        study_compat_data.to_string_lossy().into_owned(),
    );
    let effective_env_sha256 = effective_env_sha256(&env);
    let mut args = vec![verb.as_steam_argument().to_owned()];
    args.extend(argv[2..].iter().cloned());
    Ok(DispatchPlan {
        program: tool_dir.join("proton"),
        args,
        env,
        effective_env_sha256,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> BTreeMap<String, String> {
        [
            ("SteamAppId", "1091500"),
            ("SteamGameId", "1091500"),
            ("STEAM_COMPAT_APP_ID", "1091500"),
            ("STEAM_COMPAT_DATA_PATH", "/home/u/study/compatdata"),
            ("STEAM_COMPAT_CLIENT_INSTALL_PATH", "/home/u/.steam/steam"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    }

    fn argv(verb: &str) -> Vec<String> {
        ["/x/proton", verb, "/g/Cyberpunk2077.exe", "-benchmark"]
            .map(str::to_owned)
            .to_vec()
    }

    fn plan(argv: &[String], env: &BTreeMap<String, String>) -> anyhow::Result<DispatchPlan> {
        plan_dispatch(
            argv,
            env,
            SteamVerb::Run,
            Path::new("/home/u/study/compatdata/ge"),
            Path::new("/tools/GE"),
            &BTreeMap::from([("PROTON_ENABLE_WAYLAND".to_owned(), "1".to_owned())]),
        )
    }

    #[test]
    fn steams_shader_and_media_cache_paths_are_replaced_by_the_arms_own() {
        let mut steam = env();
        for key in [
            "STEAM_COMPAT_SHADER_PATH",
            "STEAM_COMPAT_MEDIA_PATH",
            "STEAM_COMPAT_TRANSCODED_MEDIA_PATH",
        ] {
            steam.insert(
                key.to_owned(),
                "/s/steamapps/shadercache/1091500".to_owned(),
            );
        }
        let plan = plan(&argv("run"), &steam).unwrap();
        assert!(
            plan.env
                .values()
                .all(|value| !value.contains("steamapps/shadercache")),
            "{:?}",
            plan.env
        );
        assert!(plan.env["STEAM_COMPAT_MEDIA_PATH"].ends_with("/media"));
    }

    #[test]
    fn a_non_utf8_variable_is_dropped_or_refused_and_never_panics() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let bytes = || OsString::from_vec(vec![120, 0xff]);
        let kept = utf8_environment([("UNRELATED".into(), bytes()), ("HOME".into(), "/h".into())])
            .unwrap();
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["HOME"]);
        assert!(utf8_environment([("STEAM_COMPAT_APP_ID".into(), bytes())]).is_err());
        assert!(utf8_environment([("MESA_GLTHREAD".into(), bytes())]).is_err());
    }

    #[test]
    fn plans_the_real_entry_point_and_ignores_steams_argv0() {
        let plan = plan(&argv("run"), &env()).unwrap();
        assert_eq!(plan.program, Path::new("/tools/GE/proton"));
        assert_eq!(plan.args[0], "run");
        assert_eq!(plan.args[1], "/g/Cyberpunk2077.exe");
        assert_eq!(plan.env["PROTON_ENABLE_WAYLAND"], "1");
    }

    #[test]
    fn steams_own_prefix_is_replaced_by_the_isolated_study_prefix() {
        let mut steam = env();
        steam.insert(
            "STEAM_COMPAT_DATA_PATH".into(),
            "/home/u/.local/share/Steam/steamapps/compatdata/1091500".into(),
        );
        let plan = plan(&argv("run"), &steam).unwrap();
        assert_eq!(
            plan.env["STEAM_COMPAT_DATA_PATH"],
            "/home/u/study/compatdata/ge"
        );
        assert!(
            !plan
                .env
                .values()
                .any(|value| value.contains("steamapps/compatdata"))
        );
    }

    #[test]
    fn the_run_verb_without_steam_app_ids_is_identified_by_the_compat_app_id() {
        let mut run = env();
        run.remove("SteamAppId");
        run.remove("SteamGameId");
        assert!(plan(&argv("run"), &run).is_ok());
    }

    #[test]
    fn steams_own_cache_location_is_tolerated_but_no_other_controlled_setting() {
        let mut steam = env();
        steam.insert(
            "DXVK_STATE_CACHE_PATH".into(),
            "/home/u/.local/share/Steam/steamapps/shadercache/1091500".into(),
        );
        assert!(plan(&argv("run"), &steam).is_ok());
        steam.insert("DXVK_STATE_CACHE_PATH".into(), "relative/cache".into());
        assert!(plan(&argv("run"), &steam).is_err());
        steam.insert("DXVK_STATE_CACHE_PATH".into(), "/c/../x".into());
        assert!(plan(&argv("run"), &steam).is_err());
        let mut other = env();
        other.insert("DXVK_STATE_CACHE".into(), "0".into());
        assert!(plan(&argv("run"), &other).is_err());
        // The other controlled keys Steam sets itself, in their real forms.
        let mut steam = env();
        for (key, value) in [
            ("PROTON_CRASH_REPORT_DIR", "/home/u/.local/share/Steam/logs"),
            ("STEAM_COMPAT_MOUNTS", "/a/steamapps:/b/lib"),
            (
                "LD_PRELOAD",
                "/home/u/.steam/steam/ubuntu12_32/gameoverlayrenderer.so:/home/u/.steam/steam/ubuntu12_64/gameoverlayrenderer.so",
            ),
        ] {
            steam.insert(key.into(), value.into());
        }
        assert!(plan(&argv("run"), &steam).is_ok());
        for (key, value) in [
            ("LD_PRELOAD", "/tmp/evil.so"),
            ("LD_PRELOAD", "/home/u/evil/gameoverlayrenderer.so"),
            ("LD_PRELOAD", ""),
            ("STEAM_COMPAT_MOUNTS", "relative:/a"),
            ("PROTON_CRASH_REPORT_DIR", "rel"),
            ("PROTON_LOG", "1"),
        ] {
            let mut bad = env();
            bad.insert(key.into(), value.into());
            assert!(plan(&argv("run"), &bad).is_err(), "{key}={value}");
        }
    }

    #[test]
    fn refuses_wrong_verb_game_prefix_and_smuggled_settings() {
        assert!(plan(&argv("waitforexitandrun"), &env()).is_err());
        assert!(plan(&argv("getcompatpath"), &env()).is_err());
        let mut other = env();
        other.insert("SteamAppId".into(), "220".into());
        assert!(plan(&argv("run"), &other).is_err());
        let mut other = env();
        other.insert("STEAM_COMPAT_APP_ID".into(), "220".into());
        assert!(plan(&argv("run"), &other).is_err());
        other.remove("STEAM_COMPAT_APP_ID");
        assert!(plan(&argv("run"), &other).is_err());
        let mut other = env();
        other.insert("SteamGameId".into(), "220".into());
        assert!(plan(&argv("run"), &other).is_err());
        let mut other = env();
        other.remove("STEAM_COMPAT_DATA_PATH");
        assert!(plan(&argv("run"), &other).is_err());
        other.insert(
            "STEAM_COMPAT_DATA_PATH".into(),
            "relative/compatdata".into(),
        );
        assert!(plan(&argv("run"), &other).is_err());
        let mut other = env();
        other.insert("DXVK_HUD".into(), "1".into());
        assert!(plan(&argv("run"), &other).is_err());
        assert!(plan(&argv("run")[..2], &env()).is_err());
    }

    #[test]
    fn undeclared_instrumentation_refuses_the_arm() {
        for (key, value) in [
            ("MANGOHUD", "1"),
            ("MANGOHUD_CONFIG", "fps_only"),
            ("MANGOHUD_DLSYM", "1"),
            ("ENABLE_VKBASALT", "1"),
            ("VKBASALT_CONFIG_FILE", "/home/u/vkbasalt.conf"),
            ("VK_INSTANCE_LAYERS", "VK_LAYER_MANGOHUD_overlay_x86_64"),
            ("VK_LOADER_LAYERS_ENABLE", "*MangoHud*"),
            // Audit 37 section 3: layer discovery and library injection are the campaign's alone too.
            ("VK_LOADER_LAYERS_ALLOW", "*"),
            ("VK_LAYER_PATH", "/home/u/layers"),
            ("VK_ADD_LAYER_PATH", "/home/u/layers"),
            ("VK_IMPLICIT_LAYER_PATH", "/home/u/implicit"),
            ("VK_ADD_IMPLICIT_LAYER_PATH", "/home/u/implicit"),
            ("LD_AUDIT", "/home/u/audit.so"),
        ] {
            let mut steam = env();
            steam.insert(key.into(), value.into());
            let error = plan(&argv("run"), &steam).unwrap_err().to_string();
            assert!(error.contains(key), "{key}: {error}");
        }
        // Steam's own overlay and shader-cache layers keep their own keys and still launch.
        let mut steam = env();
        steam.insert("ENABLE_VK_LAYER_VALVE_steam_overlay_1".into(), "1".into());
        steam.insert("ENABLE_VK_LAYER_VALVE_steam_fossilize_1".into(), "1".into());
        assert!(plan(&argv("run"), &steam).is_ok());
    }

    #[test]
    fn steam_pressure_vessel_layer_paths_are_tolerated_only_at_exact_paths() {
        for (key, value) in [
            (
                "VK_LAYER_PATH",
                "/usr/lib/pressure-vessel/overrides/share/vulkan/explicit_layer.d",
            ),
            (
                "VK_ADD_LAYER_PATH",
                "/usr/lib/pressure-vessel/overrides/share/vulkan/explicit_layer.d",
            ),
            (
                "VK_IMPLICIT_LAYER_PATH",
                "/usr/lib/pressure-vessel/overrides/share/vulkan/implicit_layer.d",
            ),
            (
                "VK_ADD_IMPLICIT_LAYER_PATH",
                "/usr/lib/pressure-vessel/overrides/share/vulkan/implicit_layer.d",
            ),
        ] {
            let mut steam = env();
            steam.insert(key.to_owned(), value.to_owned());
            assert!(plan(&argv("run"), &steam).is_ok(), "{key}={value}");
        }
        for (key, value) in [
            (
                "VK_LAYER_PATH",
                "/usr/lib/pressure-vessel/overrides/share/vulkan/explicit_layer.d:/home/u/layers",
            ),
            ("VK_ADD_IMPLICIT_LAYER_PATH", "/home/u/implicit"),
        ] {
            let mut steam = env();
            steam.insert(key.to_owned(), value.to_owned());
            assert!(plan(&argv("run"), &steam).is_err(), "{key}={value}");
        }
    }

    #[test]
    fn child_environment_is_allowlisted_and_overlay_paths_bind_to_steam_root() {
        let mut steam = env();
        steam.insert("LD_LIBRARY_PATH".into(), "/tmp/evil".into());
        steam.insert("SESSION_COOKIE".into(), "secret".into());
        let launch = plan(&argv("run"), &steam).unwrap();
        assert!(!launch.env.contains_key("LD_LIBRARY_PATH"));
        assert!(!launch.env.contains_key("SESSION_COOKIE"));
        // Ambient driver and device selection never reaches the game either.
        for key in [
            "VK_ICD_FILENAMES",
            "VK_DRIVER_FILES",
            "VK_ADD_DRIVER_FILES",
            "DRI_PRIME",
        ] {
            let mut selecting = env();
            selecting.insert(key.into(), "/tmp/other-driver".into());
            let launch = plan(&argv("run"), &selecting).unwrap();
            assert!(!launch.env.contains_key(key), "{key}");
        }
        // A value that can change the measured condition changes the digest.
        let mut other_prefix = env();
        other_prefix.insert("STEAM_COMPAT_MOUNTS".into(), "/mnt/games".into());
        assert_ne!(
            plan(&argv("run"), &other_prefix)
                .unwrap()
                .effective_env_sha256,
            launch.effective_env_sha256
        );
        assert_eq!(
            launch.env["DXVK_SHADER_CACHE_PATH"],
            "/home/u/study/cache/ge/dxvk"
        );
        assert_eq!(
            launch.env["MESA_SHADER_CACHE_DIR"],
            "/home/u/study/cache/ge/mesa"
        );
        assert_eq!(launch.env["XDG_CACHE_HOME"], "/home/u/study/cache/ge/xdg");
        assert_eq!(launch.effective_env_sha256.len(), 64);
        let mut session_only = steam.clone();
        session_only.insert("HOME".into(), "/different/home".into());
        assert_eq!(
            plan(&argv("run"), &session_only)
                .unwrap()
                .effective_env_sha256,
            launch.effective_env_sha256
        );
        for key in ["RADV_PERFTEST", "MESA_SHADER_CACHE_DIR", "AMD_VK_CACHE_DIR"] {
            let mut injected = env();
            injected.insert(key.into(), "/tmp/override".into());
            assert!(plan(&argv("run"), &injected).is_err(), "{key}");
        }
        steam.insert(
            "LD_PRELOAD".into(),
            "/home/u/.steam/steam/ubuntu12_32/gameoverlayrenderer.so".into(),
        );
        assert!(plan(&argv("run"), &steam).is_ok());
        steam.insert(
            "LD_PRELOAD".into(),
            "/home/u/evil/gameoverlayrenderer.so".into(),
        );
        assert!(plan(&argv("run"), &steam).is_err());
    }
}
