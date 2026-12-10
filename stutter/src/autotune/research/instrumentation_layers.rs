//! Which instrumentation layers a game process mapped (PLAN T-04): the actual set, not a yes or no, so that a declared
//! capture can require exactly its own producer and nothing beside it.
//!
//! Detection is by the names of mapped libraries. It cannot see a layer that carries another library's name (ReShade
//! installed as `dxgi.dll`), nor an overlay that runs outside the game process (MangoApp in the compositor), so an
//! empty set means no recognised layer was mapped, not that no layer exists.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// A recognised instrumentation or overlay layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstrumentationLayer {
    MangoHud,
    VkBasalt,
    GameMode,
    ReShade,
    ObsCapture,
    /// A Vulkan layer that is neither above nor one of the host's own (Mesa's and Steam's).
    UnknownVulkanLayer,
}

/// The layer a mapped path is, if any. Steam's and Mesa's Vulkan layers are part of every launch on this host and are
/// bound by the runtime content digest instead.
fn classify(path: &str) -> Option<InstrumentationLayer> {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if name.starts_with("libmangohud") {
        Some(InstrumentationLayer::MangoHud)
    } else if name.starts_with("libvkbasalt") {
        Some(InstrumentationLayer::VkBasalt)
    } else if name.starts_with("libgamemode") {
        Some(InstrumentationLayer::GameMode)
    } else if name.contains("reshade") {
        Some(InstrumentationLayer::ReShade)
    } else if name.starts_with("libvklayer_obs")
        || name.starts_with("libobs_vkcapture")
        || name.starts_with("libobs_glcapture")
    {
        Some(InstrumentationLayer::ObsCapture)
    } else if name.starts_with("libstutter_present_layer")
        || (name.starts_with("libvklayer_")
            && !name.starts_with("libvklayer_mesa_")
            && !name.starts_with("libvklayer_steam_"))
    {
        Some(InstrumentationLayer::UnknownVulkanLayer)
    } else {
        None
    }
}

/// Every recognised layer a process's memory map names.
pub fn mapped_layers(maps: &[u8]) -> anyhow::Result<BTreeSet<InstrumentationLayer>> {
    Ok(std::str::from_utf8(maps)?
        .lines()
        .filter_map(|line| line.splitn(6, ' ').nth(5).map(str::trim))
        .filter(|path| path.starts_with('/'))
        .filter_map(classify)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_recognised_layer_is_named_and_the_hosts_own_are_not() {
        use InstrumentationLayer::*;
        for (path, layer) in [
            ("/x/libMangoHud.so", Some(MangoHud)),
            ("/x/libMangoHud_opengl.so", Some(MangoHud)),
            ("/x/libvkbasalt.so", Some(VkBasalt)),
            ("/x/libgamemodeauto.so.0", Some(GameMode)),
            ("/game/bin/ReShade64.dll", Some(ReShade)),
            ("/x/libVkLayer_obs_vkcapture.so", Some(ObsCapture)),
            ("/x/libobs_glcapture.so", Some(ObsCapture)),
            ("/x/libVkLayer_something.so", Some(UnknownVulkanLayer)),
            ("/x/libstutter_present_layer.so", Some(UnknownVulkanLayer)),
            ("/x/libVkLayer_MESA_device_select.so", None),
            ("/x/libVkLayer_steam_overlay.so", None),
            ("/x/libvulkan_radeon.so", None),
        ] {
            assert_eq!(classify(path), layer, "{path}");
        }
        let maps = b"1-2 r-xp 0 00:20 9 /x/libMangoHud.so\n3-4 r-xp 0 00:20 8 /x/libvkbasalt.so\n5-6 rw-p 0 00:00 0 [heap]\n";
        assert_eq!(
            mapped_layers(maps).unwrap(),
            BTreeSet::from([MangoHud, VkBasalt])
        );
    }
}
