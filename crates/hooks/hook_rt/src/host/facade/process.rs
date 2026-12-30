//! Process-lifecycle facade modules (child tracking, IAT swap, watch, screen prefs, overlapped).

/// Child-process tracking facade.
pub mod child {
    use crate::host::traits::ProcessHost;

    /// Notifies the host that a child process loaded SDK `name`.
    pub fn sdk_loaded(name: &str) {
        if let Some(h) = crate::host::host() {
            ProcessHost::child_sdk_loaded(h, name);
        }
    }
}

/// Import-table swap facade.
pub mod swap {
    use crate::host::traits::ProcessHost;

    /// Registers a module for import-table swapping.
    pub fn register(base: usize, name: &str, resolve: fn(&str) -> Option<usize>) {
        if let Some(h) = crate::host::host() {
            ProcessHost::swap_register(h, base, name, resolve);
        }
    }

    /// Patches import tables of loaded modules with registered swap resolvers.
    pub fn patch_imports() {
        if let Some(h) = crate::host::host() {
            ProcessHost::swap_patch_imports(h);
        }
    }

    /// Returns how many importer modules were patched for `base`.
    pub fn importers_patched(base: usize) -> usize {
        crate::host::host().map_or(0, |h| ProcessHost::swap_importers_patched(h, base))
    }
}

/// Module-watch termination and loader-lock facade.
pub mod watch {
    use crate::host::traits::ProcessHost;

    /// Stops module watching and terminates the process with diagnostic reason `what`.
    pub fn stop(what: &str) -> ! {
        if let Some(h) = crate::host::host() {
            ProcessHost::watch_stop(h, what);
        }
        std::process::exit(1)
    }

    /// Returns whether the caller is currently executing inside the OS loader lock.
    pub fn in_loader() -> bool {
        crate::host::host().is_some_and(ProcessHost::watch_in_loader)
    }
}

/// Screen-preference lookup facade.
pub mod screen_prefs {
    use crate::host::traits::ProcessHost;
    use crate::sys::pe::Export;

    /// Returns whether screen-preference value lookups are hooked.
    pub fn get_value_hooked() -> bool {
        crate::host::host().is_some_and(ProcessHost::screen_prefs_get_value_hooked)
    }

    /// Returns whether `name` refers to a default screen-manager preference key.
    pub fn is_default(name: &str) -> Option<bool> {
        crate::host::host().map_or_else(
            || {
                let rest = name.strip_prefix("Screenmanager ")?;
                Some(rest.contains(" Default_h"))
            },
            |h| ProcessHost::screen_prefs_is_default(h, name),
        )
    }

    /// Attaches screen-preference registry hooks for `kernelbase.dll` exports.
    pub fn attach_kernelbase(exports: &[Export]) -> usize {
        crate::host::host().map_or(0, |h| {
            ProcessHost::screen_prefs_attach_kernelbase(h, exports)
        })
    }
}

/// Overlapped I/O hook installation facade.
pub mod overlapped {
    use crate::host::traits::ProcessHost;

    /// Installs overlapped I/O hooks and returns the count/result handle.
    pub fn install() -> usize {
        crate::host::host().map_or(0, ProcessHost::overlapped_install)
    }
}
