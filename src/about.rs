//! Facts about SpaceTerm that its bundles and commands share.

/// SpaceTerm's source repository, which the About panel links and Help opens.
pub(crate) const REPOSITORY: &str = "https://github.com/sadiksaifi/SpaceTerm";

#[cfg(test)]
mod tests {
    /// The copyright notice AppKit's About panel reads from the bundle.
    const COPYRIGHT: &str = "Copyright © 2026 Sadik Saifi";

    #[test]
    fn every_bundle_template_carries_the_shared_copyright() {
        for plist in [
            include_str!("../packaging/macos/spaceterm/Info.plist"),
            include_str!("../packaging/macos/preflight/Info.plist"),
            include_str!("../packaging/macos/development/Info.plist"),
        ] {
            let entry =
                format!("<key>NSHumanReadableCopyright</key>\n\t<string>{COPYRIGHT}</string>");
            assert!(plist.contains(&entry), "{plist}");
        }
    }
}
