//! Recognition of commands that change the system state: the NVIDIA driver
//! or the kernel. [`system_change`] is a pure function over the command
//! text; the caller (the approval card and the notification) attaches
//! [`SystemChange::warning`] to the "approval/request" params.
//!
//! The command may arrive wrapped in quotes, as in
//! `run_as_root "reason" "apt install -y nvidia-driver-620"`.
//!
//! Rules (contract):
//! - Driver: apt/apt-get/aptitude with install/reinstall/remove/purge/
//!   upgrade/full-upgrade/dist-upgrade/autoremove when the command names a
//!   package that holds "nvidia"; the same upgrade and autoremove words with
//!   no package at all; dpkg -i/-r/-P with "nvidia"; dkms install/remove/
//!   build/add with "nvidia"; ubuntu-drivers install/autoinstall; a file
//!   NVIDIA-Linux-\*.run.
//! - Kernel: the same apt and dpkg words with linux-image, linux-headers,
//!   linux-modules or linux-generic.
//! - When both apply, Driver wins.
//! - None: apt list, apt-cache, apt show, apt policy, dpkg -l, dkms status,
//!   nvidia-smi, modinfo, apt install of any other package, and grep or echo
//!   of these words.

/// What a command changes, when it changes the system at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemChange {
    Driver,
    Kernel,
}

impl SystemChange {
    /// The red warning shown on the approval card and in the notification.
    pub fn warning(self) -> &'static str {
        match self {
            SystemChange::Driver => {
                "This changes the NVIDIA driver. A local patch of the driver would be lost."
            }
            SystemChange::Kernel => {
                "This changes the kernel. The NVIDIA driver must be built again for it."
            }
        }
    }
}

/// Does this command text change the NVIDIA driver or the kernel?
pub fn system_change(command: &str) -> Option<SystemChange> {
    let mut driver = false;
    let mut kernel = false;
    for words in command_segments(command) {
        if words.is_empty() {
            continue;
        }
        // grep and echo of these words only quote them, they do not run them.
        if matches!(words[0].to_lowercase().as_str(), "grep" | "echo") {
            continue;
        }
        if words.iter().any(|w| is_nvidia_run_file(w)) {
            driver = true;
            continue;
        }
        match classify(&words) {
            Some(SystemChange::Driver) => driver = true,
            Some(SystemChange::Kernel) => kernel = true,
            None => {}
        }
    }
    if driver {
        Some(SystemChange::Driver)
    } else {
        kernel.then_some(SystemChange::Kernel)
    }
}

/// The command texts worth judging: the whole command, or — when the command
/// starts with `run_as_root` — each quoted argument after it (the reason and
/// the real command). A leading `sudo` is skipped.
fn command_segments(command: &str) -> Vec<Vec<String>> {
    let groups = tokenize(command);
    let start = usize::from(!groups.is_empty() && groups[0].words[0] == "sudo");
    let groups = &groups[start..];
    if groups.is_empty() {
        return Vec::new();
    }
    if groups[0].words[0] == "run_as_root" {
        return groups[1..]
            .iter()
            .filter(|g| g.quoted)
            .map(|g| g.words.clone())
            .collect();
    }
    vec![groups
        .iter()
        .flat_map(|g| g.words.iter().cloned())
        .collect()]
}

/// One chunk of words of the command text, quoted or not.
struct Group {
    words: Vec<String>,
    quoted: bool,
}

/// Split the command text into word groups: unquoted words become one group
/// each; each quoted string becomes one group holding its whitespace-
/// separated words. Unterminated quotes run to the end of the text.
fn tokenize(command: &str) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut cur = String::new();
    let mut it = command.char_indices().peekable();
    while let Some((_, c)) = it.next() {
        match c {
            q @ ('"' | '\'') => {
                flush(&mut cur, &mut groups);
                let mut quoted = String::new();
                while let Some(&(_, ch)) = it.peek() {
                    it.next();
                    if ch == q {
                        break;
                    }
                    quoted.push(ch);
                }
                let words: Vec<String> =
                    quoted.split_whitespace().map(str::to_string).collect();
                if !words.is_empty() {
                    groups.push(Group { words, quoted: true });
                }
            }
            c if c.is_whitespace() => flush(&mut cur, &mut groups),
            _ => cur.push(c),
        }
    }
    flush(&mut cur, &mut groups);
    groups
}

fn flush(cur: &mut String, groups: &mut Vec<Group>) {
    if !cur.is_empty() {
        groups.push(Group {
            words: vec![std::mem::take(cur)],
            quoted: false,
        });
    }
}

const APT_CHANGE_VERBS: &[&str] = &[
    "install",
    "reinstall",
    "remove",
    "purge",
    "upgrade",
    "full-upgrade",
    "dist-upgrade",
    "autoremove",
];

/// The upgrade-family words that trigger on their own, with no package.
const APT_BARE_VERBS: &[&str] = &["upgrade", "full-upgrade", "dist-upgrade", "autoremove"];

const KERNEL_PACKAGES: &[&str] =
    &["linux-image", "linux-headers", "linux-modules", "linux-generic"];

fn classify(words: &[String]) -> Option<SystemChange> {
    match words[0].to_lowercase().as_str() {
        "apt" | "apt-get" | "aptitude" => apt_change(words),
        "dpkg" => dpkg_change(words),
        "dkms" => dkms_change(words),
        "ubuntu-drivers" => ubuntu_drivers_change(words),
        _ => None,
    }
}

fn apt_change(words: &[String]) -> Option<SystemChange> {
    let mut change_verb = false;
    let mut bare_verb = false;
    let mut nvidia = false;
    let mut kernel = false;
    let mut package = false;
    for w in &words[1..] {
        let wl = w.to_lowercase();
        if wl.starts_with('-') {
            continue;
        }
        if APT_CHANGE_VERBS.contains(&wl.as_str()) {
            change_verb = true;
            if APT_BARE_VERBS.contains(&wl.as_str()) {
                bare_verb = true;
            }
            continue;
        }
        package = true;
        if wl.contains("nvidia") {
            nvidia = true;
        } else if is_kernel_package(&wl) {
            kernel = true;
        }
    }
    if !change_verb {
        return None;
    }
    if nvidia {
        return Some(SystemChange::Driver);
    }
    if kernel {
        return Some(SystemChange::Kernel);
    }
    if !package && bare_verb {
        return Some(SystemChange::Driver);
    }
    None
}

fn dpkg_change(words: &[String]) -> Option<SystemChange> {
    let mut action = false;
    let mut nvidia = false;
    let mut kernel = false;
    for w in &words[1..] {
        // dpkg flags are case-sensitive: -P is purge, -p is print-avail.
        if w.starts_with('-') {
            if matches!(w.as_str(), "-i" | "-r" | "-P" | "--install" | "--remove" | "--purge") {
                action = true;
            }
            continue;
        }
        let wl = w.to_lowercase();
        if wl.contains("nvidia") {
            nvidia = true;
        } else if is_kernel_package(&wl) {
            kernel = true;
        }
    }
    if !action {
        return None;
    }
    if nvidia {
        return Some(SystemChange::Driver);
    }
    if kernel {
        return Some(SystemChange::Kernel);
    }
    None
}

const DKMS_VERBS: &[&str] = &["install", "remove", "build", "add"];

fn dkms_change(words: &[String]) -> Option<SystemChange> {
    let verb = words[1..].iter().find(|w| !w.starts_with('-'));
    let Some(verb) = verb else {
        return None;
    };
    if !DKMS_VERBS.contains(&verb.to_lowercase().as_str()) {
        return None;
    }
    if words.iter().any(|w| w.to_lowercase().contains("nvidia")) {
        return Some(SystemChange::Driver);
    }
    None
}

fn ubuntu_drivers_change(words: &[String]) -> Option<SystemChange> {
    let verb = words[1..].iter().find(|w| !w.starts_with('-'))?;
    match verb.to_lowercase().as_str() {
        "install" | "autoinstall" => Some(SystemChange::Driver),
        _ => None,
    }
}

fn is_kernel_package(word: &str) -> bool {
    KERNEL_PACKAGES.iter().any(|k| word.contains(k))
}

/// A file `NVIDIA-Linux-*.run` (any path prefix, any case).
fn is_nvidia_run_file(word: &str) -> bool {
    let wl = word.to_lowercase();
    wl.contains("nvidia-linux-") && wl.ends_with(".run")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_driver(command: &str) {
        assert_eq!(system_change(command), Some(SystemChange::Driver), "{command}");
    }

    fn is_kernel(command: &str) {
        assert_eq!(system_change(command), Some(SystemChange::Kernel), "{command}");
    }

    fn is_none(command: &str) {
        assert_eq!(system_change(command), None, "{command}");
    }

    #[test]
    fn warnings_are_the_exact_strings() {
        assert_eq!(
            SystemChange::Driver.warning(),
            "This changes the NVIDIA driver. A local patch of the driver would be lost."
        );
        assert_eq!(
            SystemChange::Kernel.warning(),
            "This changes the kernel. The NVIDIA driver must be built again for it."
        );
    }

    #[test]
    fn apt_installs_a_nvidia_package() {
        is_driver("apt install -y nvidia-driver-620");
        is_driver("apt-get install nvidia-driver-620");
        is_driver("aptitude install nvidia-driver-620");
    }

    #[test]
    fn apt_reinstall_remove_purge_a_nvidia_package() {
        is_driver("apt reinstall nvidia-driver-535");
        is_driver("apt-get remove nvidia-utils-550");
        is_driver("aptitude purge libnvidia-compute-550");
    }

    #[test]
    fn apt_upgrade_words_with_a_nvidia_package() {
        is_driver("apt upgrade nvidia-driver-620");
    }

    #[test]
    fn apt_upgrade_words_with_no_package() {
        is_driver("apt upgrade");
        is_driver("apt-get full-upgrade");
        is_driver("aptitude dist-upgrade");
        is_driver("apt autoremove");
        is_driver("apt autoremove --purge");
    }

    #[test]
    fn the_command_inside_quotes_is_recognized() {
        is_driver("run_as_root \"update the driver\" \"apt install -y nvidia-driver-620\"");
        is_driver("run_as_root 'kernel bump' 'apt upgrade'");
        is_driver("sudo apt install -y nvidia-driver-620");
    }

    #[test]
    fn dpkg_installs_removes_purges_nvidia() {
        is_driver("dpkg -i nvidia-driver-620.deb");
        is_driver("dpkg -r nvidia-driver-620");
        is_driver("dpkg -P nvidia-kernel-common-550");
    }

    #[test]
    fn dkms_manages_nvidia() {
        is_driver("dkms install nvidia/550.90.07");
        is_driver("dkms remove nvidia/550.90.07 --all");
        is_driver("dkms build nvidia/550.90.07");
        is_driver("dkms add -m nvidia -v 550.90.07");
    }

    #[test]
    fn ubuntu_drivers_install_and_autoinstall() {
        is_driver("ubuntu-drivers install");
        is_driver("ubuntu-drivers autoinstall");
    }

    #[test]
    fn the_nvidia_run_file() {
        is_driver("./NVIDIA-Linux-x86_64-550.90.07.run");
        is_driver("sh NVIDIA-Linux-x86_64-550.90.07.run");
    }

    #[test]
    fn apt_kernel_packages() {
        is_kernel("apt install linux-image-6.8.0-45-generic");
        is_kernel("apt-get remove linux-headers-generic");
        is_kernel("apt purge linux-modules-6.8.0-45");
        is_kernel("aptitude install linux-generic");
    }

    #[test]
    fn dpkg_kernel_packages() {
        is_kernel("dpkg -i linux-image-6.8.0-45-generic.deb");
        is_kernel("dpkg -r linux-headers-6.8.0-45");
        is_kernel("dpkg -P linux-modules-extra-6.8.0-45");
    }

    #[test]
    fn driver_wins_when_both_apply() {
        is_driver("apt install nvidia-driver-620 linux-image-generic");
        is_driver("dpkg -i nvidia-driver-620.deb linux-image-6.8.0-45.deb");
    }

    #[test]
    fn inspection_commands_are_none() {
        is_none("apt list --installed");
        is_none("apt list nvidia");
        is_none("apt-cache search nvidia");
        is_none("apt show nvidia-driver-620");
        is_none("apt policy nvidia-driver-620");
        is_none("dpkg -l | grep nvidia");
        is_none("dkms status");
        is_none("dkms status nvidia/550.90.07");
        is_none("nvidia-smi");
        is_none("modinfo nvidia");
    }

    #[test]
    fn other_packages_and_words_are_none() {
        is_none("apt install firefox");
        is_none("apt install libx11-6");
        is_none("dkms install virtualbox/7.0");
        is_none("ubuntu-drivers list");
        is_none("ubuntu-drivers devices");
    }

    #[test]
    fn grep_and_echo_of_these_words_are_none() {
        is_none("grep nvidia /var/log/syslog");
        is_none("grep -rn nvidia-driver /etc");
        is_none("echo \"apt install -y nvidia-driver-620\"");
        is_none("echo apt install nvidia-driver-620");
        is_none("echo NVIDIA-Linux-x86_64-550.90.07.run");
    }
}