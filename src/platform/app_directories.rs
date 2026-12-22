#[cfg(test)]
pub(crate) use spaceterm_directories::APP_DIR_NAME;
#[cfg(target_os = "macos")]
pub(crate) use spaceterm_directories::desktop_channel_directory;
pub(crate) use spaceterm_directories::{
    AppDirectories, AppDirectoryEnvironment, AppDirectoryRoot, DirectoryError,
};
