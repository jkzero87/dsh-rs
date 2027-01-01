//! Recognition of commands that change the system state: the NVIDIA driver
//! or the kernel. [`system_change`] is a pure function over the command
//! text; the caller (the approval card and the notification) attaches
//! [`SystemChange::warning`] to the "approval/request" params.
//!
//! The command may arrive wrapped in quotes, as in
//! `run_as_root "reason" "apt install -y nvidia-driver-620"`.
//!
//! The text is judged simple command by simple command: it splits at `;`,
//! `&&`, `||`, `|`, `&` and new lines outside quotes (the `&` of a
//! redirection such as `2>&1` is not a separator), and each simple command
//! is judged on its own. A command word is compared by its file name, so
//! `/usr/bin/apt` is `apt` and `~/.local/bin/run_as_root` is `run_as_root`.
//! Before the command word, `VAR=value` words and the wrappers `sudo`,
//! `pkexec`, `env`, `nohup`, `nice`, `ionice`, `timeout` and `time` — with
//! their options and the values of those options — are skipped. The first
//! quoted text of `run_as_root` is the reason and is never judged; each
//! later quoted text is judged as a command text of its own, and the text
//! of `sh -c`, `bash -c`, `sh -lc` and `bash -lc` likewise. `grep`, `rg`,
//! `echo` and `printf` skip only their own simple command, not the rest of
//! the line.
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
    judge_text(command)
}

/// Judge a whole command text: split it into simple commands and judge each
/// one. Driver wins when both kinds appear.
fn judge_text(text: &str) -> Option<SystemChange> {
    let mut driver = false;
    let mut kernel = false;
    for piece in split_simple_commands(text) {
        match judge_simple(&piece) {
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

/// Split a command text into simple commands at `;`, `&&`, `||`, `|`, `&`
/// and new lines, outside quotes. The `&` of a redirection (`2>&1`, `&>`)
/// is not a separator.
fn split_simple_commands(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut prev: Option<char> = None;
    let mut it = text.char_indices().peekable();
    while let Some((_, c)) = it.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q {
                quote = None;
            }
            prev = Some(c);
            continue;
        }
        match c {
            q @ ('"' | '\'') => {
                quote = Some(q);
                cur.push(c);
            }
            ';' | '\n' => {
                parts.push(std::mem::take(&mut cur));
            }
            '&' => {
                let next = it.peek().map(|&(_, ch)| ch);
                if next == Some('&') {
                    it.next();
                    parts.push(std::mem::take(&mut cur));
                } else if prev == Some('>') || next == Some('>') {
                    // the & of a redirection: 2>&1 or &>file
                    cur.push('&');
                } else {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            '|' => {
                if it.peek().map(|&(_, ch)| ch) == Some('|') {
                    it.next();
                }
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
        prev = Some(c);
    }
    parts.push(cur);
    parts
}

/// Judge one simple command text. None when it does not change the system.
fn judge_simple(text: &str) -> Option<SystemChange> {
    let groups = tokenize(text);
    // Skip the prefix words: VAR=value words, and the wrappers with their
    // options and the values of those options.
    let mut i = 0;
    while i < groups.len() {
        let first = groups[i].words[0].clone();
        if !groups[i].quoted && is_assignment(&first) {
            i += 1;
            continue;
        }
        // A quoted word right after an assignment word is that variable's
        // value, not the command.
        if groups[i].quoted
            && i > 0
            && !groups[i - 1].quoted
            && is_assignment(&groups[i - 1].words[0])
        {
            i += 1;
            continue;
        }
        let base = basename(&first);
        if WRAPPERS.contains(&base.as_str()) {
            i += 1;
            while i < groups.len() && !groups[i].quoted && groups[i].words[0].starts_with('-') {
                let opt = groups[i].words[0].clone();
                i += 1;
                if option_takes_value(&base, &opt) && !has_inline_value(&opt) && i < groups.len() {
                    i += 1;
                }
            }
            // `timeout` takes a duration word after its options.
            if base == "timeout"
                && i < groups.len()
                && !groups[i].quoted
                && !groups[i].words[0].starts_with('-')
            {
                i += 1;
            }
            continue;
        }
        break;
    }
    let rest = &groups[i..];
    if rest.is_empty() {
        return None;
    }
    let words: Vec<String> = rest
        .iter()
        .flat_map(|g| g.words.iter().cloned())
        .collect();
    let cmd = basename(&words[0]);
    match cmd.as_str() {
        "run_as_root" => {
            let quoted: Vec<&Group> = rest[1..].iter().filter(|g| g.quoted).collect();
            if !quoted.is_empty() {
                // The first quoted text is the reason: it is never judged.
                let mut driver = false;
                let mut kernel = false;
                for g in &quoted[1..] {
                    match judge_text(&g.text) {
                        Some(SystemChange::Driver) => driver = true,
                        Some(SystemChange::Kernel) => kernel = true,
                        None => {}
                    }
                }
                return if driver {
                    Some(SystemChange::Driver)
                } else {
                    kernel.then_some(SystemChange::Kernel)
                };
            }
        }
        "sh" | "bash" => {
            // The script of `sh -c` / `bash -c` / `-lc` is a command text.
            if rest.len() > 2 && matches!(rest[1].words[0].as_str(), "-c" | "-lc") {
                return judge_text(&rest[2].text);
            }
        }
        "grep" | "rg" | "echo" | "printf" => return None,
        _ => {}
    }
    if words.iter().any(|w| is_nvidia_run_file(w)) {
        return Some(SystemChange::Driver);
    }
    classify(&words)
}

/// Words before the real command that do not judge: the command word comes
/// after them.
const WRAPPERS: &[&str] = &[
    "sudo",
    "pkexec",
    "env",
    "nohup",
    "nice",
    "ionice",
    "timeout",
    "time",
];

/// Does this option of `wrapper` take the next word as its value?
fn option_takes_value(wrapper: &str, opt: &str) -> bool {
    if let Some(name) = opt.strip_prefix("--") {
        let name = name.split('=').next().unwrap_or(name);
        return match wrapper {
            "sudo" => matches!(
                name,
                "user" | "group" | "host" | "prompt" | "role" | "type" | "command" | "chdir"
            ),
            "nice" => name == "adjustment",
            "ionice" => matches!(name, "class" | "class-data"),
            "timeout" => matches!(name, "signal" | "kill-after"),
            "time" => matches!(name, "output" | "format"),
            _ => false,
        };
    }
    let Some(letter) = opt.strip_prefix('-').and_then(|o| o.chars().next()) else {
        return false;
    };
    match wrapper {
        "sudo" => matches!(letter, 'u' | 'g' | 'h' | 'p' | 'r' | 'R' | 't' | 'c' | 'a'),
        "env" => matches!(letter, 'u' | 'C'),
        "nice" => letter == 'n',
        "ionice" => matches!(letter, 'c' | 'n'),
        "timeout" => matches!(letter, 's' | 'k'),
        "time" => matches!(letter, 'o' | 'f'),
        _ => false,
    }
}

/// Does the option word carry its own value (`-n5`, `--user=root`)?
fn has_inline_value(opt: &str) -> bool {
    if let Some(rest) = opt.strip_prefix("--") {
        return rest.contains('=');
    }
    opt.strip_prefix('-')
        .map(|o| o.chars().count() > 1)
        .unwrap_or(false)
}

/// A `VAR=value` word: a name of letters, digits and underscores, then `=`.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The file name of a command word: `/usr/bin/apt` is `apt`, `apt` is `apt`.
fn basename(word: &str) -> String {
    std::path::Path::new(word)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| word.to_string())
}

/// One chunk of words of the command text, quoted or not.
struct Group {
    words: Vec<String>,
    quoted: bool,
    /// The raw text of the group: the content of the quotes without the
    /// quote marks for a quoted group, the word itself for an unquoted one.
    text: String,
}

/// Split the command text into word groups: unquoted words become one group
/// each; each quoted string becomes one group holding its whitespace-
/// separated words and its raw text. Unterminated quotes run to the end of
/// the text.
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
                    groups.push(Group {
                        words,
                        quoted: true,
                        text: quoted,
                    });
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
        let word = std::mem::take(cur);
        groups.push(Group {
            words: vec![word.clone()],
            quoted: false,
            text: word,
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
    match basename(&words[0]).to_lowercase().as_str() {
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
    fn timeout_skips_its_duration() {
        is_driver("timeout 600 apt install -y nvidia-driver-620");
        is_driver("sudo timeout 600 apt install -y nvidia-driver-620");
        is_driver("run_as_root 'update the driver' 'timeout 600 apt install -y nvidia-driver-620'");
        is_none("timeout 600 cargo test");
    }

    #[test]
    fn an_assignments_quoted_value_is_skipped() {
        is_driver("DEBIAN_FRONTEND=\"noninteractive\" apt-get install -y nvidia-dkms-595-open");
        is_driver("sudo DEBIAN_FRONTEND=\"noninteractive\" apt-get install -y nvidia-dkms-595-open");
        is_driver("run_as_root 'noninteractive install' 'DEBIAN_FRONTEND=\"noninteractive\" apt-get install -y nvidia-dkms-595-open'");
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

    #[test]
    fn the_real_forms_of_the_driver_commands_are_driver() {
        // The command that really replaced the driver.
        is_driver(
            "/home/jkzero/.local/bin/run_as_root \"Instalar driver NVIDIA 620 y reiniciar\" \"apt install -y nvidia-driver-620 2>&1 | tail -30; echo ===VERIFICACION===; dpkg -l | grep nvidia; shutdown -r +2\"",
        );
        is_driver("cd /tmp && apt install -y nvidia-driver-620");
        is_driver("DEBIAN_FRONTEND=noninteractive apt-get install -y nvidia-dkms-595-open");
        is_driver("sudo -n apt install nvidia-driver-620");
        is_driver("set -o pipefail; /usr/bin/apt install -y nvidia-driver-620 | tail -5");
        is_driver("bash -c \"dkms remove nvidia/595.112.13 --all\"");
    }

    #[test]
    fn the_kernel_command_behind_echo_is_kernel() {
        is_kernel("echo start; apt purge linux-image-7.0.0-48-generic");
    }

    #[test]
    fn the_lookalike_commands_are_none() {
        is_none("cd /tmp && dpkg -l | grep nvidia");
        is_none("run_as_root \"apt install nvidia-driver-620\" \"apt install -y vulkan-tools\"");
        is_none("echo \"apt install nvidia-driver-620\" && ls");
        is_none("git log | grep \"dkms install nvidia\"");
        is_none("apt list --installed | grep linux-image");
    }
}