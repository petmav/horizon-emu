//! What differs between the hosts the emulator builds on (macOS, Linux and
//! Windows), kept here so that the emulator itself carries no platform
//! `cfg`: files ([`fs`]), guest memory ([`mem`]), socket readiness and the
//! host's resolver ([`net`]) and the control socket ([`local`]).

pub mod fs;
pub mod local;
pub mod mem;
pub mod net;
