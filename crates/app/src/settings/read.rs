//! Reading [`Settings`] from its file, setting by setting.
//!
//! `#[derive(Deserialize)]` would do the same, but puts the reading of every setting into one
//! function: with this many settings that was 0.7 MB of the exe, and as much again in what cleans
//! up half-read settings. Here each type is read by one function that all settings of that type
//! share.

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::{HANDLED_KEYS, Settings, known_sections, lenient_field, string_list};
use crate::session_state::OLD_KEYS;

/// Puts `key`'s value into `slot`, which keeps its default when the file doesn't have the key.
#[inline(never)]
fn plain<T: DeserializeOwned>(
    keys: &mut Map<String, Value>,
    key: &str,
    slot: &mut T,
) -> serde_json::Result<()> {
    if let Some(value) = keys.remove(key) {
        *slot = T::deserialize(value)
            .map_err(|err| serde_json::Error::custom(format_args!("{key}: {err}")))?;
    }
    Ok(())
}

/// [`plain`] through `read`, for settings with rules of their own.
#[inline(never)]
fn with<T>(
    keys: &mut Map<String, Value>,
    key: &str,
    slot: &mut T,
    read: fn(Value) -> serde_json::Result<T>,
) -> serde_json::Result<()> {
    if let Some(value) = keys.remove(key) {
        *slot = read(value)?;
    }
    Ok(())
}

/// [`plain`] for a setting a later version may add values to ([`lenient_field`]).
#[inline(never)]
fn lenient<T: DeserializeOwned + Default>(
    keys: &mut Map<String, Value>,
    key: &str,
    slot: &mut T,
) -> serde_json::Result<()> {
    if let Some(value) = keys.remove(key) {
        *slot = lenient_field(value, key)?;
    }
    Ok(())
}

fn video_thumbnail_percent(value: Value) -> serde_json::Result<u8> {
    let percent = u64::deserialize(value)
        .map_err(|err| serde_json::Error::custom(format_args!("video_thumbnail_percent: {err}")))?;
    Ok(percent.min(95) as u8)
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        from_keys(Map::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

/// Defines `from_keys`. Taking [`Settings`] apart names every field, so one left out of the lists
/// below doesn't compile.
macro_rules! settings {
    (
        plain: $($plain:ident)*;
        custom: $($custom:ident)*;
        lenient: $($lenient:ident)*;
        sections: $($sections:ident)*;
        keys: $($list:ident)*;
    ) => {
        /// The settings in `keys`: the defaults, with what the file holds on top.
        fn from_keys(mut keys: Map<String, Value>) -> serde_json::Result<Settings> {
            let mut settings = Settings::default();
            let Settings {
                version,
                other,
                $($plain,)* $($custom,)* $($lenient,)* $($sections,)* $($list,)*
            } = &mut settings;
            // New settings are of this version; a file without one is from before versions.
            *version = 0;
            plain(&mut keys, "version", version)?;
            $(plain(&mut keys, stringify!($plain), $plain)?;)*
            $(with(&mut keys, stringify!($custom), $custom, video_thumbnail_percent)?;)*
            $(lenient(&mut keys, stringify!($lenient), $lenient)?;)*
            $(with(&mut keys, stringify!($sections), $sections, known_sections)?;)*
            $(with(&mut keys, stringify!($list), $list, string_list)?;)*
            // What is left has no setting here. `HANDLED_KEYS`: migrations read those from the
            // raw file, or this version writes them itself, so keeping them would write them
            // twice or bring an old switch back. `OLD_KEYS`: the session an older version kept
            // here, which lives in its own file now (`session_state.rs`). Dropped here, so every
            // way of reading settings (the file, a backup, a plain `serde_json` read) leaves them
            // out.
            keys.retain(|key, _| {
                !HANDLED_KEYS.contains(&key.as_str()) && !OLD_KEYS.contains(&key.as_str())
            });
            *other = keys;
            Ok(settings)
        }
    };
}

settings! {
    plain:
        pinned saved_searches favorites quick_access_seen recycle_pinned one_tab_per_folder
        double_click_closes_tab preview_pane
        external_preview external_preview_switch vlc_path global_search search_skip_build_dirs
        search_history remember_folders remember_commands home_recent_files search_network
        search_network_auto search_network_excluded
        search_skipped_drives search_excluded search_defaults_added_back
        net_places_removed remote_places
        insecure_http dav_redirects place_names favorite_names favorite_files hidden_places sidebar_collapsed
        sidebar_peek sidebar_follow
        layout_tip_seen font background_image background_opacity ui_scale sidebar_width
        sidebar_split show_hidden show_extensions show_thumbnails network_thumbnails
        video_thumbnail_percentages
        sort_descending default_icon_size remember_folder_views keep_running open_folders_in_arke
        win_e_opens_arke single_window swipe_nav fast_recycle fast_copy confirm_recycle
        warn_extension_change queue_same_drive verify_copies external_copy double_click_up
        folder_sizes hide_dotfiles show_protected single_click point_to_select show_checkboxes
        status_chip group_rows group_folders_own details_tree full_dates show_modified show_created column_widths
        preview_width preview_room preview_split preview_info_hidden look_width look_height video_volume
        video_muted column_view_widths
        show_type show_size show_extension show_attributes show_link_target show_dimensions
        show_length column_order decimal_sizes kb_sizes tray_icon menu_hidden menu_order menu_layout
        menu_pinned menu_pin_owners
        menu_pin_types menu_pin_seen pin_hint_seen expand_more_options more_options_rows mft_list
        shortcuts recent_commands update_auto update_checked update_dismissed update_route
        redirection_guard_by_policy taskbar_pins_id whats_new_auto whats_new_seen
        whats_new_previewed open_with_extra autostart start_menu start_menu_offered
        onboarding_done onboarding_offered;
    custom:
        video_thumbnail_percent;
    lenient:
        tab_layout tab_strip_place new_tab last_tab density search_default theme dark_shade accent
        tint material copy_path_style start_location sort_by folders default_view nav_scope
        language drag_default update_channel_choice group_by;
    sections:
        collapsed_sections hidden_sections;
    keys:
        sidebar_order pane_bar_order pane_bar_hidden nav_hidden nav_sidebar_top nav_pane_bar
        home_hidden;
}

#[cfg(test)]
mod tests {
    use super::Settings;

    #[test]
    fn video_thumbnail_position_defaults_and_clamps() {
        let defaults: Settings = serde_json::from_str("{}").expect("default settings");
        assert_eq!(defaults.video_thumbnail_percent, 15);

        let zero: Settings =
            serde_json::from_str(r#"{"video_thumbnail_percent":0}"#).expect("zero is valid");
        assert_eq!(zero.video_thumbnail_percent, 0);

        let high: Settings =
            serde_json::from_str(r#"{"video_thumbnail_percent":255}"#).expect("u8 is valid");
        assert_eq!(high.video_thumbnail_percent, 95);
    }

    #[test]
    fn video_thumbnail_percentages_default_and_parse_valid_entries() {
        let defaults: Settings = serde_json::from_str("{}").expect("default settings");
        assert_eq!(defaults.video_thumbnail_percentages, "3, 5, 10");
        let replaced: Settings =
            serde_json::from_str(r#"{"video_thumbnail_count":5}"#).expect("old setting ignored");
        assert_eq!(replaced.video_thumbnail_percentages, "3, 5, 10");
        assert!(!replaced.other.contains_key("video_thumbnail_count"));
        assert_eq!(
            super::super::parse_video_thumbnail_percentages(" 3.5, nope, 10, 100, -1, 20, 30, 40"),
            [3.5, 10.0, 100.0, 20.0, 30.0]
        );
        assert_eq!(
            super::super::parse_video_thumbnail_percentages("NaN, inf, -0.5, 100.1"),
            [3.0, 5.0, 10.0]
        );
        assert_eq!(super::super::parse_video_thumbnail_percentages("0"), [0.0]);
    }

    #[test]
    fn saved_searches_round_trip_through_settings() {
        let settings: Settings = serde_json::from_str(
            r#"{"saved_searches":[{"root_path":"C:\\Movies","query":"res:4k","name":"4K Movies"}]}"#,
        )
        .expect("saved search settings");
        assert_eq!(settings.saved_searches.len(), 1);
        assert_eq!(settings.saved_searches[0].root_path, r"C:\Movies");
        assert_eq!(settings.saved_searches[0].query, "res:4k");
        assert_eq!(settings.saved_searches[0].name, "4K Movies");
        let encoded = serde_json::to_value(&settings).expect("serialize settings");
        assert_eq!(encoded["saved_searches"][0]["query"], "res:4k");
    }
}
