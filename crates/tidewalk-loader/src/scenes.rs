//! `TIDEWALK_SKIP_TO_IIS=1` (off without it): skips the opening scenes at start.
//! Purpose: sets the skip flag on every launch, since Tidewalk passes no command
//! line; applied only when the argc test bytes are found at their site.
//!
//! `TIDEWALK_SKIP_TO_IIS=all`: also plays every scene at full rate, marked or not.
//! Purpose: removes the mark test at both reader sites; applied only when both
//! mark test byte sequences are found.

/// Site of the argc test. Purpose: replaced by the flag store; applied only when ARGV_TEST_BYTES match here.
pub const ARGV_TEST: u32 = 0x221625c;
pub const ARGV_TEST_BYTES: [u8; 9] = [0x83, 0xf9, 0x02, 0x7c, 0x22, 0x48, 0x8b, 0x4a, 0x08];

/// Flag address and jump target of the store.
pub const SKIP_FLAG: u32 = 0x74fc238;
pub const EPILOGUE: u32 = 0x2216283;

/// Mark test before each scene call. Purpose: removed under `all`; applied only when MARK_TEST_BYTES match at each site.
pub const MARK_TESTS: [u32; 2] = [0x2348f7b, 0x2348fdb];
pub const MARK_TEST_BYTES: [u8; 6] = [0xf6, 0x46, 0x7c, 0x01, 0x74, 0x10];

/// Replacement for the argc test. Purpose: sets the flag and jumps to the epilogue; same length as the test.
pub fn set_flag_code() -> Vec<u8> {
    let at = ARGV_TEST;
    let mut c = vec![0xc6, 0x05];
    c.extend(((SKIP_FLAG as i64 - (at + 7) as i64) as i32).to_le_bytes());
    c.push(1);
    c.extend([0xeb, (EPILOGUE - (at + 9)) as u8]);
    c
}

/// The patches `setting` asks for (`1` or `all`), as (rva, old, new).
pub fn patches(setting: &str) -> Vec<(u32, Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    if setting != "1" && setting != "all" {
        return out;
    }
    out.push((ARGV_TEST, ARGV_TEST_BYTES.to_vec(), set_flag_code()));
    if setting == "all" {
        for at in MARK_TESTS {
            let mut code = MARK_TEST_BYTES.to_vec();
            code[4..].fill(0x90);
            out.push((at, MARK_TEST_BYTES.to_vec(), code));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_is_the_titles_own() {
        assert_eq!(set_flag_code(), [0xc6, 0x05, 0xd5, 0x5f, 0x2e, 0x05, 0x01, 0xeb, 0x1e]);
        assert_eq!(set_flag_code().len(), ARGV_TEST_BYTES.len());
        // Purpose: the replacement's jump reaches the same target as the original.
        assert_eq!(ARGV_TEST + 5 + ARGV_TEST_BYTES[4] as u32, EPILOGUE);
    }

    #[test]
    fn settings() {
        assert!(patches("").is_empty());
        assert!(patches("0").is_empty());
        assert_eq!(patches("1").len(), 1);
        let all = patches("all");
        assert_eq!(all.len(), 3);
        assert_eq!(all[1].2, [0xf6, 0x46, 0x7c, 0x01, 0x90, 0x90]);
    }
}
