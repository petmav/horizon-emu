//! The CPU backend: what runs the guest's code at EL1 and EL0.
//!
//! On Apple silicon that is the host's own CPU ([`crate::hvf`]); anywhere
//! else it is an emulated Cortex-A57 ([`crate::unicorn`]). Both have the
//! same interface, and give the same exits: an exception the guest takes to
//! EL1 is the guest's own business, and one that the architecture takes to
//! EL2 or EL3 comes back as an [`Exit`] with its `ESR_EL2` syndrome.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use crate::hvf::*;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub use crate::unicorn::*;
