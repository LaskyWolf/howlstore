//! The system the store runs on, for every QML file: `SystemInfo.name`, `SystemInfo.arch`, `SystemInfo.metadataCommand`.

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    #[auto_cxx_name]
    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        /// The system's name ("CachyOS Linux", "Fedora Linux"): the label of its repository packages
        #[qproperty(QString, name, READ, CONSTANT)]
        /// Arch or a system built on it: pacman, the AUR, orphan packages and service restarts exist only there
        #[qproperty(bool, arch, READ, CONSTANT)]
        /// The command that installs the repository apps' descriptions and icons
        #[qproperty(QString, metadata_command, READ, CONSTANT)]
        type SystemInfo = super::SystemInfoRust;
    }
}

use cxx_qt_lib::QString;

pub struct SystemInfoRust {
    name: QString,
    arch: bool,
    metadata_command: QString,
}

impl Default for SystemInfoRust {
    fn default() -> Self {
        let system = howlstore_system::system::current();
        Self { name: QString::from(&system.name), arch: system.is_arch(), metadata_command: QString::from(system.metadata_command()) }
    }
}
