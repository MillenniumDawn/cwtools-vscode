//! The editor's province map: each scan reads the `map/definition.csv` in effect, and a
//! change of that file makes the next pass a full one.

use std::path::PathBuf;
use std::sync::Arc;

use super::stat_signature_for_paths;
use crate::Backend;
use crate::paths::uri_to_path_str;

impl Backend {
    /// The `map/definition.csv` in effect under the current rules and settings.
    fn province_map_file(&self) -> Option<PathBuf> {
        let ruleset = self.state.rules.read().ruleset.clone()?;
        let (workspace, parent_roots, vanilla, ignore_files, ignore_dirs) = {
            let config = self.state.config.read();
            if !cwtools_driver::uses_province_map(config.game()?, &ruleset) {
                return None;
            }
            (
                PathBuf::from(uri_to_path_str(config.workspace_uri.as_deref()?)),
                config.parent_roots.clone(),
                config.vanilla_dir.clone(),
                config.ignore_file_patterns.clone(),
                config.ignore_dir_patterns.clone(),
            )
        };
        cwtools_driver::province_map_file(
            &workspace,
            &parent_roots,
            vanilla.as_deref(),
            &ignore_files,
            &ignore_dirs,
        )
    }

    /// Whether the file in effect differs from the one the last scan read. False before the
    /// first scan, which reads it anyway.
    pub(super) fn province_map_moved(&self) -> bool {
        let read = *self.state.province_map_stamp.lock();
        read.is_some_and(|stamp| {
            stamp != stat_signature_for_paths(self.province_map_file().as_deref())
        })
    }

    /// Read the province map in effect into the index.
    pub(super) fn reload_province_map(&self) {
        let file = self.province_map_file();
        // Stamped before the read, so a write during it still counts as a change.
        let stamp = stat_signature_for_paths(file.as_deref());
        let provinces = file.as_deref().and_then(cwtools_driver::read_province_map);
        *self.state.province_map_stamp.lock() = Some(stamp);
        let changed = {
            let mut info = self.state.info_service.write();
            let changed = info.type_index.provinces != provinces;
            if changed {
                Arc::make_mut(&mut info.type_index).provinces = provinces;
            }
            changed
        };
        if changed {
            // Closed files still hold diagnostics from the old map. Should this scan not
            // finish, the next quiet pass must not skip.
            *self.state.last_scan_fingerprint.lock() = None;
            self.bump_info_revision();
        }
    }
}
