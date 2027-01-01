//! Which version comes next: the rules of the two feeds, with no network and no files.
//!
//! A step forward needs only a newer version. A step back (a nightly build whose person chose
//! Stable) also needs a release that can read the data of this one: each release says which data
//! it reads (`packaging/data-format`, in its release notes).

use semver::Version;
use velopack::{UpdateInfo, VelopackAsset};

/// The pack ID of every release. It names the packages and the updater's folders: never change it.
pub const PACK_ID: &str = "Hyperbox";

/// The data this build writes. The pack scripts put the same file in the release notes.
const DATA: &str = include_str!("../../../../packaging/data-format");
/// The releases that people can go back to and that do not say their data in their notes.
const UNMARKED: ([&str; 2], Format) = (["0.1.84", "0.1.85"], Format([27, 16, 0]));

/// The versions of the data on disk: the mail store, the queue of changes, and everything else
/// (raise the last one when an older version cannot read a file that this one writes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format([u32; 3]);

impl Format {
    /// "27.16.0"
    fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.trim().split('.').map(|n| n.parse().ok());
        let format = Self([numbers.next()??, numbers.next()??, numbers.next()??]);
        numbers.next().is_none().then_some(format)
    }

    pub fn of_this_build() -> Self {
        Self::parse(DATA).expect("packaging/data-format holds three numbers")
    }

    /// This format, or the newer schema that is on disk.
    pub fn with_disk(self, [store, queue]: [u32; 2]) -> Self {
        let Self([own_store, own_queue, rest]) = self;
        Self([own_store.max(store), own_queue.max(queue), rest])
    }

    /// The data that a release reads; `None` when the feed does not say it.
    fn of(asset: &VelopackAsset) -> Option<Self> {
        let marked = asset
            .NotesMarkdown
            .split_once("<!-- data:")
            .and_then(|(_, rest)| rest.split_once("-->"))
            .and_then(|(format, _)| Self::parse(format));
        marked.or_else(|| {
            UNMARKED
                .0
                .contains(&asset.Version.as_str())
                .then_some(UNMARKED.1)
        })
    }

    /// A release with this format can open data that `writer` wrote.
    fn reads(self, writer: Self) -> bool {
        self.0.iter().zip(writer.0).all(|(own, data)| *own >= data)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Feed {
    Stable,
    Nightly,
}

/// The releases of one feed that this app can install: `(version, asset)`, with a full package.
pub struct Releases(Vec<(Version, VelopackAsset)>);

impl Releases {
    /// A feed with no full package is a broken feed, never "nothing newer".
    pub fn read(feed: Feed, assets: Vec<VelopackAsset>) -> Result<Self, String> {
        let usable: Vec<_> = assets
            .into_iter()
            .filter(|a| a.PackageId == PACK_ID && a.Size > 0 && a.SHA256.len() == 64)
            // A plain file name: the download adds it to the feed's folder.
            .filter(|a| {
                a.FileName.ends_with(".nupkg")
                    && a.FileName
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
            })
            .filter_map(|a| Some((Version::parse(&a.Version).ok()?, a)))
            .filter(|(version, _)| feed == Feed::Nightly || version.pre.is_empty())
            .collect();
        let releases = Self(usable);
        match releases.newest() {
            Some(_) => Ok(releases),
            None => Err("the feed has no release".into()),
        }
    }

    fn full(&self) -> impl Iterator<Item = &(Version, VelopackAsset)> {
        self.0
            .iter()
            .filter(|(_, a)| a.Type.eq_ignore_ascii_case("Full"))
    }

    fn newest(&self) -> Option<&(Version, VelopackAsset)> {
        self.full().max_by(|(a, _), (b, _)| a.cmp(b))
    }

    /// The delta to `target`, when it starts from the package that is on this computer. A delta
    /// is made from the release just before its own in the feed; on another one it makes a
    /// broken package.
    fn delta(
        &self,
        target: &Version,
        local: Option<&(Version, VelopackAsset)>,
    ) -> Option<(VelopackAsset, VelopackAsset)> {
        let (local, package) = local?;
        let before = self.full().map(|(v, _)| v).filter(|v| *v < target).max()?;
        if local != before {
            return None;
        }
        self.0
            .iter()
            .find(|(v, a)| v == target && a.Type.eq_ignore_ascii_case("Delta"))
            .map(|(_, delta)| (package.clone(), delta.clone()))
    }
}

#[derive(Debug)]
pub enum Choice {
    /// Nothing to install.
    Newest,
    /// The person wants Stable, and the stable release cannot read the data of this nightly.
    Waits,
    Update(Box<UpdateInfo>, Feed),
}

/// This build and what it has on disk.
pub struct Running {
    pub version: Version,
    /// The data this build reads. A newer version must read it too.
    pub data: Format,
    /// The data on disk: newer than `data` when an older build replaced a newer one. A step back
    /// must read it. It never stops a step forward, which is the way out of that state.
    pub disk: Format,
    /// The newest full package in the updater's folder: the base of a delta.
    pub package: Option<(Version, VelopackAsset)>,
}

impl Running {
    /// A person who follows the stable releases.
    pub fn stable(&self, releases: &Releases) -> Choice {
        let Some((version, asset)) = releases.newest() else {
            return Choice::Newest;
        };
        if *version > self.version {
            return self.forward(releases, Feed::Stable);
        }
        // Only a nightly build goes back. A stable one whose release was taken away stays.
        if *version == self.version || self.version.pre.is_empty() {
            return Choice::Newest;
        }
        if !Format::of(asset).is_some_and(|format| format.reads(self.disk)) {
            return Choice::Waits;
        }
        let update = UpdateInfo {
            TargetFullRelease: asset.clone(),
            IsDowngrade: true,
            ..UpdateInfo::default()
        };
        Choice::Update(Box::new(update), Feed::Stable)
    }

    /// A person who follows the nightly builds gets the newer of the two feeds: just after a
    /// stable release, the last nightly is older than it. One feed is enough to find an update;
    /// "nothing newer" needs the nightly feed.
    pub fn nightly(
        &self,
        nightly: Result<Releases, String>,
        stable: Result<Releases, String>,
    ) -> Result<Choice, String> {
        let newest = |r: &Result<Releases, String>| {
            r.as_ref()
                .ok()
                .and_then(|r| r.newest())
                .map(|(v, _)| v.clone())
        };
        let from_stable = newest(&stable) > newest(&nightly);
        let choice = match (&nightly, &stable) {
            (_, Ok(stable)) if from_stable => self.forward(stable, Feed::Stable),
            (Ok(nightly), _) => self.forward(nightly, Feed::Nightly),
            _ => Choice::Newest,
        };
        match (choice, nightly) {
            (Choice::Newest, Err(e)) => Err(e),
            (choice, _) => Ok(choice),
        }
    }

    fn forward(&self, releases: &Releases, feed: Feed) -> Choice {
        let Some((version, asset)) = releases.newest() else {
            return Choice::Newest;
        };
        // A newer version that reads only older data would open no mail: leave it.
        let readable = Format::of(asset).is_none_or(|format| format.reads(self.data));
        if *version <= self.version || !readable {
            return Choice::Newest;
        }
        let (base, deltas) = releases
            .delta(version, self.package.as_ref())
            .map_or((None, Vec::new()), |(base, delta)| {
                (Some(base), vec![delta])
            });
        let update = UpdateInfo {
            TargetFullRelease: asset.clone(),
            BaseRelease: base,
            DeltasToTarget: deltas,
            IsDowngrade: false,
        };
        Choice::Update(Box::new(update), feed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(version: &str, kind: &str, data: &str) -> VelopackAsset {
        VelopackAsset {
            PackageId: PACK_ID.into(),
            Version: version.into(),
            Type: kind.into(),
            FileName: format!(
                "Hyperbox-{version}-linux-x86_64-{}.nupkg",
                kind.to_lowercase()
            ),
            SHA256: "0".repeat(64),
            Size: 1,
            NotesMarkdown: match data {
                "" => String::new(),
                data => format!("- A change\n\n<!-- data: {data} -->\n"),
            },
            ..VelopackAsset::default()
        }
    }
    fn full(version: &str, data: &str) -> VelopackAsset {
        asset(version, "Full", data)
    }
    fn feed(feed: Feed, assets: &[VelopackAsset]) -> Result<Releases, String> {
        Releases::read(feed, assets.to_vec())
    }
    fn stable(assets: &[VelopackAsset]) -> Releases {
        feed(Feed::Stable, assets).unwrap()
    }
    fn running(version: &str) -> Running {
        Running {
            version: Version::parse(version).unwrap(),
            data: Format([27, 16, 0]),
            disk: Format([27, 16, 0]),
            package: None,
        }
    }
    /// "0.1.85 stable", "0.1.84 stable back", "newest" or "waits".
    fn told(choice: Choice) -> String {
        match choice {
            Choice::Newest => "newest".into(),
            Choice::Waits => "waits".into(),
            Choice::Update(update, feed) => format!(
                "{} {}{}",
                update.TargetFullRelease.Version,
                if feed == Feed::Stable {
                    "stable"
                } else {
                    "nightly"
                },
                if update.IsDowngrade { " back" } else { "" }
            ),
        }
    }

    #[test]
    fn the_marker_is_the_data_of_this_build() {
        let Format([store, queue, _]) = Format::of_this_build();
        assert_eq!(store, hyperbox_store::SCHEMA_VERSION);
        assert_eq!(queue, hyperbox_sync::QUEUE_SCHEMA_VERSION);
    }

    #[test]
    fn a_marker_is_three_numbers() {
        assert_eq!(
            Format::of(&full("1.0.0", "28.16.1")),
            Some(Format([28, 16, 1]))
        );
        for bad in ["28.16", "28.16.1.4", "x.y.z", "-1.0.0", "99999999999.1.1"] {
            assert_eq!(Format::of(&full("1.0.0", bad)), None, "{bad}");
        }
        let open = VelopackAsset {
            NotesMarkdown: "<!-- data: 28.16.1".into(),
            ..full("1.0.0", "")
        };
        assert_eq!(Format::of(&open), None);
    }

    #[test]
    fn a_nightly_goes_back_to_a_stable_that_reads_its_data() {
        let back = |version, data| {
            told(running("0.1.86-nightly.3").stable(&stable(&[full(version, data)])))
        };
        assert_eq!(back("0.1.83", "27.16.0"), "0.1.83 stable back");
        assert_eq!(back("0.1.83", "28.17.0"), "0.1.83 stable back");
        // Older data in any part, or a release that does not say it.
        assert_eq!(back("0.1.85", "26.16.0"), "waits");
        assert_eq!(back("0.1.85", "27.15.9"), "waits");
        assert_eq!(back("0.1.83", ""), "waits");
        // The releases before the marker.
        assert_eq!(back("0.1.84", ""), "0.1.84 stable back");
        assert_eq!(back("0.1.85", ""), "0.1.85 stable back");
        // The next stable release is a normal update.
        assert_eq!(back("0.1.86", ""), "0.1.86 stable");
    }

    #[test]
    fn the_exception_ends_with_newer_data() {
        let mut nightly = running("0.1.86-nightly.3");
        (nightly.data, nightly.disk) = (Format([28, 16, 0]), Format([28, 16, 0]));
        for version in UNMARKED.0 {
            assert_eq!(told(nightly.stable(&stable(&[full(version, "")]))), "waits");
        }
    }

    #[test]
    fn newer_data_on_disk_stops_a_step_back_only() {
        for schemas in [[28, 16], [27, 17]] {
            let mut nightly = running("0.1.86-nightly.3");
            nightly.disk = nightly.data.with_disk(schemas);
            let next = |version| told(nightly.stable(&stable(&[full(version, "27.16.0")])));
            assert_eq!(next("0.1.85"), "waits", "{schemas:?}");
            assert_eq!(next("0.1.86"), "0.1.86 stable", "{schemas:?}");
        }
        // Older data, or none yet, changes nothing.
        let own = Format([27, 16, 0]);
        assert_eq!(own.with_disk([26, 0]), own);
    }

    #[test]
    fn a_stable_build_never_goes_back() {
        let releases = stable(&[full("0.1.84", "27.16.0")]);
        assert_eq!(told(running("0.1.85").stable(&releases)), "newest");
        assert_eq!(told(running("0.1.84").stable(&releases)), "newest");
        assert_eq!(told(running("0.1.83").stable(&releases)), "0.1.84 stable");
    }

    #[test]
    fn a_release_that_cannot_read_the_data_is_never_installed() {
        assert_eq!(
            told(running("0.1.84").stable(&stable(&[full("0.1.85", "26.16.0")]))),
            "newest"
        );
    }

    #[test]
    fn a_nightly_person_gets_the_newer_of_both_feeds() {
        let next = |version: &str, nightly: Result<&str, ()>, last_stable: Result<&str, ()>| {
            let read = |kind, version: Result<&str, ()>| match version {
                Ok(v) => feed(kind, &[full(v, "27.16.0")]),
                Err(()) => Err("offline".into()),
            };
            running(version)
                .nightly(
                    read(Feed::Nightly, nightly),
                    read(Feed::Stable, last_stable),
                )
                .map(told)
        };
        let ok = |t: &str| Ok(t.to_owned());
        assert_eq!(
            next("0.1.84", Ok("0.1.85-nightly.2"), Ok("0.1.84")),
            ok("0.1.85-nightly.2 nightly")
        );
        assert_eq!(
            next("0.1.85-nightly.9", Ok("0.1.85-nightly.10"), Ok("0.1.84")),
            ok("0.1.85-nightly.10 nightly")
        );
        assert_eq!(
            next("0.1.85-nightly.9", Ok("0.1.85-nightly.9"), Ok("0.1.85")),
            ok("0.1.85 stable")
        );
        assert_eq!(
            next("0.1.85", Ok("0.1.86-nightly.1"), Ok("0.1.85")),
            ok("0.1.86-nightly.1 nightly")
        );
        // Never back.
        assert_eq!(
            next("0.1.85", Ok("0.1.85-nightly.9"), Ok("0.1.85")),
            ok("newest")
        );
        assert_eq!(
            next("0.1.85-nightly.9", Ok("0.1.85-nightly.8"), Ok("0.1.84")),
            ok("newest")
        );
        // One feed is down.
        assert_eq!(
            next("0.1.84", Ok("0.1.85-nightly.2"), Err(())),
            ok("0.1.85-nightly.2 nightly")
        );
        assert_eq!(
            next("0.1.85-nightly.9", Err(()), Ok("0.1.85")),
            ok("0.1.85 stable")
        );
        assert!(next("0.1.85-nightly.9", Err(()), Ok("0.1.84")).is_err());
        assert!(next("0.1.85-nightly.9", Err(()), Err(())).is_err());
    }

    #[test]
    fn a_feed_without_a_usable_release_is_an_error() {
        let bad = |change: fn(&mut VelopackAsset)| {
            let mut asset = full("0.1.85", "");
            change(&mut asset);
            feed(Feed::Stable, &[asset]).is_err()
        };
        assert!(feed(Feed::Stable, &[]).is_err());
        assert!(bad(|a| a.PackageId = "Other".into()));
        assert!(bad(|a| a.Version = "newest".into()));
        assert!(bad(|a| a.SHA256 = String::new()));
        assert!(bad(|a| a.Size = 0));
        assert!(bad(|a| a.FileName = "../Hyperbox.nupkg".into()));
        assert!(bad(|a| a.FileName = "https://example.com/x.nupkg".into()));
        assert!(bad(|a| a.Type = "Delta".into()));
        // The stable feed never gives a nightly.
        assert!(bad(|a| a.Version = "0.1.86-nightly.1".into()));
    }

    #[test]
    fn a_delta_starts_only_from_the_release_before() {
        let releases = [
            full("0.1.86", ""),
            asset("0.1.86", "Delta", ""),
            full("0.1.85", ""),
        ];
        let deltas = |on_disk: Option<&str>, assets: &[VelopackAsset]| {
            let mut app = running("0.1.84");
            app.package = on_disk.map(|v| (Version::parse(v).unwrap(), full(v, "")));
            let Choice::Update(update, _) = app.stable(&stable(assets)) else {
                panic!("no update");
            };
            assert_eq!(
                update.BaseRelease.is_some(),
                !update.DeltasToTarget.is_empty()
            );
            update.DeltasToTarget.len()
        };
        assert_eq!(deltas(Some("0.1.85"), &releases), 1);
        // A version was skipped, or nothing is on disk.
        assert_eq!(deltas(Some("0.1.84"), &releases), 0);
        assert_eq!(deltas(None, &releases), 0);
        // The feed does not say what the delta starts from, or has a delta of another version.
        assert_eq!(deltas(Some("0.1.85"), &releases[..2]), 0);
        assert_eq!(
            deltas(
                Some("0.1.85"),
                &[
                    full("0.1.86", ""),
                    asset("0.1.85", "Delta", ""),
                    full("0.1.85", "")
                ]
            ),
            0
        );
    }
}
