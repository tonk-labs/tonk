//! The exit codes of the `sapling` binary.
//!
//! This is the one place that defines them. See PDD001, "The Client Output".
//! Codes `1` to `4` keep the meanings that the Tonk CLI gives them. Codes `64`
//! and up come from the BSD `sysexits` convention.

/// An exit code of the `sapling` binary.
///
/// Codes `2` and `3` are reserved. Tonk uses them for an analysis error and a
/// commit error, and Sapling keeps them free so that the two tables agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Exit {
    /// Success.
    Success = 0,
    /// The daemon refused the request with a 4xx status. Tonk: parse error.
    Refused = 1,
    /// A local IO failure. Tonk: IO error.
    Io = 4,
    /// Bad flags or arguments. `EX_USAGE`.
    Usage = 64,
    /// No daemon is available. `EX_UNAVAILABLE`.
    Unavailable = 69,
    /// The daemon failed with a 5xx status, or the client failed internally.
    /// `EX_SOFTWARE`.
    Internal = 70,
    /// A daemon already runs. `EX_TEMPFAIL`.
    AlreadyRunning = 75,
    /// A service sent data that breaks its contract, such as bytes of a file
    /// that do not verify against its hash. `EX_PROTOCOL`.
    Protocol = 76,
    /// The runtime directory or the data directory is unsafe, the socket path
    /// is too long, or the data directory belongs to another daemon.
    /// `EX_CONFIG`.
    Config = 78,
}

impl Exit {
    /// The numeric code that the process exits with.
    pub fn code(self) -> u8 {
        self as u8
    }
}

impl From<Exit> for std::process::ExitCode {
    fn from(exit: Exit) -> Self {
        Self::from(exit.code())
    }
}

#[cfg(test)]
mod tests {
    use super::Exit;

    #[test]
    fn it_matches_the_table_in_pdd001() {
        let table = [
            (Exit::Success, 0),
            (Exit::Refused, 1),
            (Exit::Io, 4),
            (Exit::Usage, 64),
            (Exit::Unavailable, 69),
            (Exit::Internal, 70),
            (Exit::AlreadyRunning, 75),
            (Exit::Protocol, 76),
            (Exit::Config, 78),
        ];

        for (exit, code) in table {
            assert_eq!(exit.code(), code, "{exit:?}");
        }
    }
}
