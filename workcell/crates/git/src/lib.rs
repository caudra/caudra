//! Opening git repositories so that no object read can allocate without bound.
//!
//! A packed object can be stored as a chain of deltas over a base of any size, so even a small
//! object can take gigabytes to rebuild. Every repository opened here carries
//! `gitoxide.objects.allocLimit`, which gix checks against every size a loose object, a pack
//! entry, a delta chain or a delta result declares before it allocates for it, and refuses the
//! read with an allocation-limit error otherwise.

#[cfg(debug_assertions)]
use std::env;
use std::error::Error;
use std::path::{Path, PathBuf};

use gix::error::{Class, ResourceExhaustionKind, classify};
use gix::odb::find::Header;
use gix::open::Options;
use gix::{Repository, ThreadSafeRepository};

#[cfg(debug_assertions)]
pub mod testing;

/// The most bytes one allocation for a git object may take. Rebuilding an object from a delta
/// holds its base, its result and the delta data at once, so this fits every object GitHub
/// accepts (100 MiB) rebuilt from a delta, twelve times the largest blob measured in this
/// repository (20.8 MiB) and in Godot's (16.6 MiB).
pub const MAX_OBJECT_ALLOCATION_BYTES: usize = 256 * 1024 * 1024;
/// The most deltas a header-checked read rebuilds an object through. gix bounds the memory of a
/// chain but not its length, and each link copies up to half the allocation limit, which took
/// 5.8 ms for each 64 MiB measured, so this keeps such a read under a minute. `git pack-objects` never writes a
/// longer chain, and the packs measured hold none past 50.
pub const MAX_DELTA_CHAIN: u32 = 4095;
/// Set in a debug build's environment, it has every repository opened here read objects without
/// gix's allocation limit, as gix 0.92 reads them, for tests of what else bounds a read.
#[cfg(debug_assertions)]
pub const UNBOUNDED_VARIABLE: &str = "WORKCELL_GIT_UNBOUNDED";
const ALLOC_LIMIT_KEY: &str = "gitoxide.objects.allocLimit";
const ALLOCATION_LIMIT: Class = Class::ResourceExhaustion(ResourceExhaustionKind::AllocationLimit);
const ALLOCATION_FAILURE: Class =
    Class::ResourceExhaustion(ResourceExhaustionKind::AllocationFailure);

/// `options` with every object read bounded by [`MAX_OBJECT_ALLOCATION_BYTES`]. It sets the
/// options' API configuration overrides, which outrank every configuration file.
pub fn bounded(options: Options) -> Options {
    #[cfg(debug_assertions)]
    if env::var_os(UNBOUNDED_VARIABLE).is_some() {
        return options;
    }
    options.config_overrides([format!("{ALLOC_LIMIT_KEY}={MAX_OBJECT_ALLOCATION_BYTES}")])
}

/// [`gix::open`] with every object read bounded.
pub fn open(path: impl Into<PathBuf>) -> gix::Result<Repository> {
    gix::open_opts(path, bounded(Options::default()))
}

/// [`gix::discover`] with every object read bounded, keeping the options gix picks for the
/// repository's trust level.
pub fn discover(directory: &Path) -> gix::Result<Repository> {
    ThreadSafeRepository::discover_opts(directory, Default::default(), |options, _| {
        bounded(options)
    })
    .map(Into::into)
}

/// Whether the object `header` describes is rebuilt through more than [`MAX_DELTA_CHAIN`]
/// deltas. Finding the header follows the chain without rebuilding anything.
pub fn chain_too_long(header: &Header) -> bool {
    header
        .num_deltas()
        .is_some_and(|deltas| deltas > MAX_DELTA_CHAIN)
}

/// Whether `error` comes from an object whose size, or the size of what rebuilding it takes,
/// is over [`MAX_OBJECT_ALLOCATION_BYTES`].
pub fn is_over_limit(error: &(dyn Error + 'static)) -> bool {
    classify(error).has(ALLOCATION_LIMIT)
}

/// Whether `error` comes from an allocation for an object that the system refused, as one past
/// a process's memory cap is refused.
pub fn is_out_of_memory(error: &(dyn Error + 'static)) -> bool {
    classify(error).has(ALLOCATION_FAILURE)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gix::ObjectId;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::testing::{Link, write_pack};

    const TIP: &[u8] = b"tip";
    const LINK: &[u8] = b"link";
    const SMALL_BASE: u64 = 1024;
    const HUGE_BASE: u64 = MAX_OBJECT_ALLOCATION_BYTES as u64 + 1;
    const LONG_CHAIN: usize = 1000;
    const MISSING: &[u8] = b"0123456789abcdef0123456789abcdef01234567";
    const RAISED_LIMIT: &str = "[gitoxide \"objects\"]\n\tallocLimit = 4294967296\n";

    fn bare_repository() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        gix::init_bare(dir.path()).unwrap();
        dir
    }

    fn read(repo: &Repository, id: ObjectId) -> gix::Result<Vec<u8>> {
        Ok(repo.find_object(id)?.detach().data)
    }

    /// Half of a long chain, then links that double [`LINK`] until it is over `size` bytes,
    /// then the other half ending in [`TIP`].
    fn chain_swelling_past(size: usize) -> Vec<Link> {
        let doublings = (0..).find(|n| LINK.len() << n > size).unwrap();
        let mut chain = vec![Link::Insert(LINK); LONG_CHAIN / 2];
        chain.extend(vec![Link::Double; doublings]);
        chain.extend(vec![Link::Insert(LINK); LONG_CHAIN / 2]);
        chain.push(Link::Insert(TIP));
        chain
    }

    #[test_case(HUGE_BASE, vec![Link::Insert(TIP)] ; "small_delta_of_a_huge_base")]
    #[test_case(SMALL_BASE, chain_swelling_past(MAX_OBJECT_ALLOCATION_BYTES / 2) ; "long_chain_through_a_link_too_big_to_rebuild")]
    fn reading_an_object_over_the_limit_is_refused(base_size: u64, chain: Vec<Link>) {
        let dir = bare_repository();
        let tip = write_pack(&dir.path().join("objects"), base_size, &chain);
        let repo = open(dir.path()).unwrap();

        let error = read(&repo, tip).unwrap_err();

        assert!(is_over_limit(&error), "{error:?}");
    }

    #[test_case(SMALL_BASE, vec![Link::Insert(TIP)] ; "small_delta_of_a_small_base")]
    #[test_case(SMALL_BASE, vec![Link::Insert(TIP); LONG_CHAIN] ; "long_chain_of_small_links")]
    #[test_case(SMALL_BASE, chain_swelling_past(MAX_OBJECT_ALLOCATION_BYTES / 8) ; "long_chain_through_a_link_within_the_limit")]
    fn reading_an_object_within_the_limit_succeeds(base_size: u64, chain: Vec<Link>) {
        let dir = bare_repository();
        let tip = write_pack(&dir.path().join("objects"), base_size, &chain);
        let repo = open(dir.path()).unwrap();

        assert_eq!(read(&repo, tip).unwrap(), TIP);
    }

    #[test_case(MAX_DELTA_CHAIN as usize => false ; "at_the_limit")]
    #[test_case(MAX_DELTA_CHAIN as usize + 1 => true ; "past_the_limit")]
    fn a_chain_is_too_long(links: usize) -> bool {
        let dir = bare_repository();
        let tip = write_pack(
            &dir.path().join("objects"),
            SMALL_BASE,
            &vec![Link::Insert(TIP); links],
        );
        let repo = open(dir.path()).unwrap();

        chain_too_long(&repo.find_header(tip).unwrap())
    }

    #[test]
    fn a_missing_object_is_not_over_the_limit() {
        let dir = bare_repository();
        let repo = open(dir.path()).unwrap();

        let error = read(&repo, ObjectId::from_hex(MISSING).unwrap()).unwrap_err();

        assert!(!is_over_limit(&error), "{error:?}");
    }

    #[test]
    fn discovered_repositories_are_bounded() {
        let dir = bare_repository();
        let tip = write_pack(&dir.path().join("objects"), HUGE_BASE, &[Link::Insert(TIP)]);
        let repo = discover(dir.path()).unwrap();

        assert!(is_over_limit(&read(&repo, tip).unwrap_err()));
    }

    #[test]
    fn the_repository_configuration_cannot_raise_the_limit() {
        let dir = bare_repository();
        let config = dir.path().join("config");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str(RAISED_LIMIT);
        fs::write(&config, text).unwrap();
        let tip = write_pack(&dir.path().join("objects"), HUGE_BASE, &[Link::Insert(TIP)]);
        let repo = open(dir.path()).unwrap();

        assert!(is_over_limit(&read(&repo, tip).unwrap_err()));
    }
}
