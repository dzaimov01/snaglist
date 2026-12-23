//! Keeps a program from writing outside its own folders.
//!
//! This uses Landlock, which Linux has had since version 5.13 and which needs
//! no special rights. A caged program can still read every file its user can
//! and can still use the network; what it loses is the ability to create,
//! change, rename or delete anything outside the folders it was given.

use std::path::PathBuf;

pub use imp::{Cage, enter, supported};

#[cfg(target_os = "linux")]
mod imp {
    use super::PathBuf;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    // The rights Landlock knows that change the file system, by the version
    // of Landlock that introduced them.
    const WRITE_FILE: u64 = 1 << 1;
    const REMOVE_DIR: u64 = 1 << 4;
    const REMOVE_FILE: u64 = 1 << 5;
    const MAKE_CHAR: u64 = 1 << 6;
    const MAKE_DIR: u64 = 1 << 7;
    const MAKE_REG: u64 = 1 << 8;
    const MAKE_SOCK: u64 = 1 << 9;
    const MAKE_FIFO: u64 = 1 << 10;
    const MAKE_BLOCK: u64 = 1 << 11;
    const MAKE_SYM: u64 = 1 << 12;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;

    const VERSION_ONLY: u32 = 1;
    const RULE_PATH_BENEATH: u32 = 1;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneath {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// The version of Landlock this kernel offers, or less than 1 for none.
    fn version() -> libc::c_long {
        // SAFETY: with this flag the call reads nothing and only returns a number.
        unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<libc::c_void>(),
                0usize,
                VERSION_ONLY,
            )
        }
    }

    /// Every way of changing the file system that this kernel can refuse.
    fn changes(version: libc::c_long) -> u64 {
        let mut rights = WRITE_FILE
            | REMOVE_DIR
            | REMOVE_FILE
            | MAKE_CHAR
            | MAKE_DIR
            | MAKE_REG
            | MAKE_SOCK
            | MAKE_FIFO
            | MAKE_BLOCK
            | MAKE_SYM;
        if version >= 2 {
            rights |= REFER;
        }
        if version >= 3 {
            rights |= TRUNCATE;
        }
        rights
    }

    /// True if programs can be caged on this machine.
    pub fn supported() -> bool {
        version() >= 1
    }

    /// A set of rules, ready for a program to enter just before it starts.
    pub struct Cage(OwnedFd);

    impl Cage {
        /// A cage whose occupant may change files in these folders only.
        /// A few devices every program expects to write to, such as
        /// `/dev/null`, stay writable as well.
        pub fn around(folders: &[PathBuf]) -> io::Result<Cage> {
            let version = version();
            if version < 1 {
                return Err(io::Error::last_os_error());
            }
            let handled = changes(version);
            let attr = RulesetAttr {
                handled_access_fs: handled,
            };
            // SAFETY: the pointer and the size describe `attr`, which lives
            // for the length of the call.
            let made = unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    &attr as *const RulesetAttr,
                    std::mem::size_of::<RulesetAttr>(),
                    0u32,
                )
            };
            if made < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the call succeeded, so this is a new descriptor that
            // nothing else owns. Landlock opens it close-on-exec.
            let ruleset = unsafe { OwnedFd::from_raw_fd(made as RawFd) };

            for folder in folders {
                allow(&ruleset, folder, handled)?;
            }
            let on_a_file = handled & (WRITE_FILE | TRUNCATE);
            for device in [
                "/dev/null",
                "/dev/zero",
                "/dev/full",
                "/dev/tty",
                "/dev/random",
                "/dev/urandom",
            ] {
                // A machine without one of these has nothing to allow.
                let _ = allow(&ruleset, Path::new(device), on_a_file);
            }
            Ok(Cage(ruleset))
        }

        pub fn fd(&self) -> RawFd {
            self.0.as_raw_fd()
        }
    }

    fn allow(ruleset: &OwnedFd, path: &Path, rights: u64) -> io::Result<()> {
        let target = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(path)?;
        let rule = PathBeneath {
            allowed_access: rights,
            parent_fd: target.as_raw_fd(),
        };
        // SAFETY: the pointer describes `rule`, which lives for the length
        // of the call, and both descriptors are open.
        let added = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset.as_raw_fd(),
                RULE_PATH_BENEATH,
                &rule as *const PathBeneath,
                0u32,
            )
        };
        if added != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Puts the calling process in the cage for good, along with everything
    /// it starts. Meant for the moment between fork and exec: it makes two
    /// plain system calls and nothing else.
    pub fn enter(cage: RawFd) -> io::Result<()> {
        // SAFETY: plain system calls on a descriptor the caller keeps open.
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::syscall(libc::SYS_landlock_restrict_self, cage, 0u32) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::PathBuf;
    use std::io;

    pub fn supported() -> bool {
        false
    }

    /// There is no cage on this system; none can be made.
    pub struct Cage(());

    impl Cage {
        pub fn around(_folders: &[PathBuf]) -> io::Result<Cage> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        pub fn fd(&self) -> i32 {
            -1
        }
    }

    pub fn enter(_cage: i32) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}
