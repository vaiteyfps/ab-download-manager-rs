//! From a link to what there is to download.

use super::playlist::{self, MediaPlaylist, Playlist, Rendition, Variant};
use super::{HlsInfo, Track, VariantInfo, error};
use crate::http::{RequestSpec, read_limited, send};
use crate::{Error, Result};
use reqwest::Client;
use std::cmp::Reverse;
use url::Url;

const MAX_PLAYLIST_BYTES: usize = 16 * 1024 * 1024;

/// Work out what to download for the link of `request`: the video, and its sound if that
/// comes separately (so never nothing). `variant` is the address of the quality that the user
/// chose; `None` = the best.
pub(crate) async fn plan(client: &Client, request: &RequestSpec, variant: Option<&str>) -> Result<Vec<Track>> {
    let Loaded { url, playlist } = load(client, request, &request.url).await?;
    let (variants, audio) = match playlist {
        Playlist::Media(playlist) => return Ok(vec![Track { suffix: "", url, playlist }]),
        Playlist::Master { variants, audio } => (variants, audio),
    };
    let chosen = match variant {
        Some(address) => chosen(&variants, address).ok_or_else(|| error("the chosen quality is no longer offered"))?,
        None => best(&variants, &audio).ok_or_else(|| error("no playable variant"))?,
    };
    let mut tracks = vec![load_track(client, request, &chosen.url, "").await?];
    if let Some(sound) = separate_sound(chosen, &audio) {
        tracks.push(load_track(client, request, sound, " (audio)").await?);
    }
    Ok(tracks)
}

/// What there is to know about the stream at the link of `request`.
pub(crate) async fn inspect(client: &Client, request: &RequestSpec) -> Result<HlsInfo> {
    let (mut variants, audio) = match load(client, request, &request.url).await?.playlist {
        Playlist::Media(playlist) => return Ok(describe(Vec::new(), Some(&playlist))),
        Playlist::Master { variants, audio } => (variants, audio),
    };
    // The qualities are worth showing even if the best of them cannot be read right now.
    let best = best(&variants, &audio);
    let separate_sound = best.is_some_and(|best| separate_sound(best, &audio).is_some());
    let track = match best {
        Some(best) => load_track(client, request, &best.url, "").await.ok(),
        None => None,
    };
    variants.sort_by_key(|variant| Reverse(variant.bandwidth));
    let offered = variants.iter().map(|variant| VariantInfo { uri: marked_address(variant).into(), label: label(variant, &audio) });
    Ok(HlsInfo { separate_sound, ..describe(offered.collect(), track.as_ref().map(|track| &track.playlist)) })
}

/// What to tell about a stream with these qualities, of which `playlist` was looked at.
fn describe(variants: Vec<VariantInfo>, playlist: Option<&MediaPlaylist>) -> HlsInfo {
    HlsInfo {
        variants,
        duration_secs: playlist.filter(|playlist| playlist.ended).map(MediaPlaylist::duration),
        container: playlist.map_or("ts", MediaPlaylist::container),
        encrypted: playlist.is_some_and(MediaPlaylist::is_encrypted),
        separate_sound: false,
    }
}

/// The address of a quality for the user's choice. When the download starts, the playlist is
/// read again, and many sites then give other addresses, with a new token in them. So behind a
/// `#` this one says which quality it is.
fn marked_address(variant: &Variant) -> Url {
    let mut address = variant.url.clone();
    address.set_fragment(Some(&format!("{}-{}", variant.bandwidth, variant.resolution.as_deref().unwrap_or_default())));
    address
}

/// The quality the user chose by its address: the one that still has it, or else the one that is
/// the same quality.
fn chosen<'a>(variants: &'a [Variant], address: &str) -> Option<&'a Variant> {
    let quality = Url::parse(address).ok().and_then(|url| url.fragment().map(str::to_owned));
    let is_there = |variant: &&Variant| variant.url.as_str() == address || marked_address(variant).as_str() == address;
    let is_alike = |variant: &&Variant| quality.is_some() && marked_address(variant).fragment() == quality.as_deref();
    variants.iter().find(is_there).or_else(|| variants.iter().find(is_alike))
}

/// The best quality that has its sound in the video, or just the best. One without a picture is
/// only taken if there is nothing else.
fn best<'a>(variants: &'a [Variant], audio: &[Rendition]) -> Option<&'a Variant> {
    variants.iter().max_by_key(|variant| (variant.has_picture, separate_sound(variant, audio).is_none(), variant.bandwidth))
}

/// Where the sound of a variant is, if it is not in the video itself.
fn separate_sound<'a>(variant: &Variant, audio: &'a [Rendition]) -> Option<&'a Url> {
    let group = variant.audio_group.as_ref()?;
    let offered = || audio.iter().filter(|rendition| rendition.group == *group);
    let in_video = || offered().find(|rendition| rendition.url.is_none());
    offered().find(|rendition| rendition.default).or_else(in_video).or_else(|| offered().next())?.url.as_ref()
}

/// The name of a quality, like "1080p (5000 kbps)". What matters most comes first, because the
/// list it is shown in is narrow.
fn label(variant: &Variant, audio: &[Rendition]) -> String {
    let kbps = variant.bandwidth / 1000;
    if !variant.has_picture {
        return format!("Sound only ({kbps} kbps)");
    }
    let sound = if separate_sound(variant, audio).is_some() { " + sound file" } else { "" };
    match variant.resolution.as_deref() {
        Some(resolution) => {
            let size = resolution.split_once('x').map_or_else(|| resolution.to_owned(), |(_, height)| format!("{height}p"));
            format!("{size}{sound} ({kbps} kbps)")
        }
        None if kbps > 0 => format!("{kbps} kbps{sound}"),
        None => "Default".to_owned(),
    }
}

/// A playlist, and where it came from after all redirects.
struct Loaded {
    url: Url,
    playlist: Playlist,
}

async fn load(client: &Client, request: &RequestSpec, url: &Url) -> Result<Loaded> {
    let response = send(client, request.for_url(url).get(client)).await?;
    if !response.status().is_success() {
        return Err(Error::HttpStatus(response.status().as_u16()));
    }
    let url = response.url().clone();
    let body = read_limited(response, MAX_PLAYLIST_BYTES).await?.ok_or_else(|| error("playlist too large"))?;
    let text = String::from_utf8(body).map_err(|_| error("playlist is not valid UTF-8"))?;
    let playlist = playlist::parse(&text, &url)?;
    Ok(Loaded { url, playlist })
}

async fn load_track(client: &Client, request: &RequestSpec, url: &Url, suffix: &'static str) -> Result<Track> {
    let Loaded { url, playlist } = load(client, request, url).await?;
    match playlist {
        Playlist::Media(playlist) => Ok(Track { suffix, url, playlist }),
        Playlist::Master { .. } => Err(error("nested master playlists are not supported")),
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_server::{Server, client, request};
    use super::*;

    const MASTER: &str = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",URI=\"sound.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nlow.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,AUDIO=\"aud\"\nhigh.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1000\nmaster.m3u8\n";
    const LOW: &str = "#EXTM3U\n#EXTINF:4,\n0.ts\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:2.5,\n1.ts\n#EXT-X-ENDLIST\n";
    const LIVE: &str = "#EXTM3U\n#EXTINF:4,\n0.m4s\n";

    /// The address of a file on a server with the playlists above, and a few bad ones.
    async fn address_of(name: &str) -> Url {
        let files = vec![
            ("master.m3u8", MASTER.into()),
            ("low.m3u8", LOW.into()),
            ("high.m3u8", LIVE.into()),
            ("sound.m3u8", LIVE.into()),
            ("gone.m3u8", "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=96000\nnowhere.m3u8\n".into()),
            ("large.m3u8", vec![b'#'; MAX_PLAYLIST_BYTES + 1]),
            ("binary.m3u8", b"#EXTM3U\n\xff\n".to_vec()),
        ];
        Server { files, ..Server::default() }.start().await.join(name).unwrap()
    }

    #[tokio::test]
    async fn plans_have_the_video_and_its_sound() {
        let master = address_of("master.m3u8").await;
        let (client, request) = (client(), request(&master));
        let tracks = async |variant: Option<&str>| -> Result<Vec<(String, &str)>> {
            let variant = variant.map(|name| master.join(name).unwrap().to_string());
            let tracks = plan(&client, &request, variant.as_deref()).await?;
            Ok(tracks.iter().map(|track| (track.url().path().to_owned(), track.suffix)).collect())
        };
        assert_eq!(tracks(None).await.unwrap(), [("/low.m3u8".into(), "")]);
        assert_eq!(tracks(Some("high.m3u8")).await.unwrap(), [("/high.m3u8".into(), ""), ("/sound.m3u8".into(), " (audio)")]);
        let refusal = async |variant| tracks(Some(variant)).await.unwrap_err().to_string();
        assert_eq!(refusal("other.m3u8").await, "the chosen quality is no longer offered");
        assert_eq!(refusal("master.m3u8").await, "nested master playlists are not supported");
        // A link to one quality.
        let low = plan(&client, &request.for_url(&master.join("low.m3u8").unwrap()), None).await.unwrap();
        assert_eq!((low.len(), low[0].container(), low[0].suffix), (1, "ts", ""));
    }

    #[tokio::test]
    async fn streams_are_described() {
        let about = async |name| inspect(&client(), &request(&address_of(name).await)).await.unwrap();
        let master = about("master.m3u8").await;
        let labels: Vec<&str> = master.variants.iter().map(|variant| variant.label.as_str()).collect();
        assert_eq!(labels, ["1080p + sound file (5000 kbps)", "360p (800 kbps)", "1 kbps"], "best first");
        assert!(master.variants[1].uri.ends_with("/low.m3u8#800000-640x360"));
        let low = HlsInfo { variants: Vec::new(), duration_secs: Some(6.5), container: "ts", encrypted: true, separate_sound: false };
        assert_eq!(HlsInfo { variants: Vec::new(), ..master }, low, "the one that would be taken");
        assert_eq!(about("low.m3u8").await, low);
        let live = HlsInfo { variants: Vec::new(), duration_secs: None, container: "mp4", encrypted: false, separate_sound: false };
        assert_eq!(about("high.m3u8").await, live);
        let gone = about("gone.m3u8").await;
        assert_eq!((gone.variants.len(), gone.duration_secs, gone.container), (1, None, "ts"), "still worth showing");
    }

    #[tokio::test]
    async fn bad_playlists_are_refused() {
        for (name, message) in [
            ("nowhere.m3u8", "server responded with HTTP 404"),
            ("large.m3u8", "playlist too large"),
            ("binary.m3u8", "playlist is not valid UTF-8"),
        ] {
            let request = request(&address_of(name).await);
            assert_eq!(plan(&client(), &request, None).await.unwrap_err().to_string(), message);
        }
    }

    fn variant(name: &str, bandwidth: u64, resolution: Option<&str>, audio_group: Option<&str>) -> Variant {
        let (resolution, audio_group) = (resolution.map(str::to_owned), audio_group.map(str::to_owned));
        Variant { url: address(name), bandwidth, resolution, audio_group, has_picture: true }
    }

    fn rendition(name: &str, group: &str, default: bool) -> Rendition {
        Rendition { group: group.to_owned(), url: Some(address(name)), default }
    }

    fn address(name: &str) -> Url {
        Url::parse("https://x.com/").unwrap().join(name).unwrap()
    }

    #[test]
    fn the_best_quality_with_sound_is_taken() {
        let low = || variant("low", 800_000, None, None);
        let high = || variant("high", 5_000_000, None, Some("aud"));
        let sound = [rendition("de", "aud", false), rendition("en", "aud", true), rendition("fr", "other", true)];
        assert_eq!(best(&[low(), high()], &sound), Some(&low()), "the best one lacks its sound");
        assert_eq!(best(&[low(), high()], &[]), Some(&high()), "its group has no address: the sound is in the video");
        assert_eq!(best(&[high()], &sound), Some(&high()), "nothing better on offer");
        assert_eq!(best(&[], &sound), None);
        let radio = || Variant { has_picture: false, ..variant("radio", 128_000, None, None) };
        assert_eq!(best(&[radio(), high()], &sound), Some(&high()), "a picture is more important than the sound");
        assert_eq!(best(&[radio()], &sound), Some(&radio()));
    }

    #[test]
    fn a_chosen_quality_is_found_again() {
        let list = |token: u32| {
            let one = |name: &str, size, bandwidth| variant(&format!("{token}/{name}.m3u8?t={token}"), bandwidth, Some(size), None);
            [one("360", "640x360", 800_000), one("1080", "1920x1080", 5_000_000)]
        };
        let (before, after) = (list(1), list(2));
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(chosen(&after, marked_address(old).as_str()), Some(new), "at another address");
            assert_eq!(chosen(&before, old.url.as_str()), Some(old), "chosen in an older version of the app");
            assert_eq!(chosen(&after, old.url.as_str()), None, "that version did not save which quality it was");
        }
        let other = variant("360.m3u8", 700_000, Some("640x360"), None);
        assert_eq!(chosen(&after, marked_address(&other).as_str()), None, "it is not there any more");
    }

    #[test]
    fn separate_sound_is_the_default_or_the_first() {
        let video = variant("video", 1, None, Some("aud"));
        let (german, english) = (rendition("de", "aud", false), rendition("en", "aud", true));
        assert_eq!(separate_sound(&video, &[german, english]), Some(&address("en")));
        assert_eq!(separate_sound(&video, &[rendition("de", "aud", false), rendition("fr", "aud", false)]), Some(&address("de")));
        assert_eq!(separate_sound(&video, &[rendition("fr", "other", true)]), None);
        assert_eq!(separate_sound(&variant("video", 1, None, None), &[rendition("en", "aud", true)]), None);
        // English is in the video, and other languages come separately.
        let in_video = |default| Rendition { url: None, ..rendition("en", "aud", default) };
        assert_eq!(separate_sound(&video, &[rendition("de", "aud", false), in_video(true)]), None);
        assert_eq!(separate_sound(&video, &[rendition("de", "aud", false), in_video(false)]), None);
        assert_eq!(separate_sound(&video, &[rendition("de", "aud", true), in_video(false)]), Some(&address("de")));
    }

    #[test]
    fn labels() {
        let sound = [rendition("en", "aud", true)];
        let name = |bandwidth, resolution, group| label(&variant("a", bandwidth, resolution, group), &sound);
        assert_eq!(name(5_000_000, Some("1920x1080"), None), "1080p (5000 kbps)");
        assert_eq!(name(5_000_000, Some("1920x1080"), Some("aud")), "1080p + sound file (5000 kbps)");
        assert_eq!(name(96_000, None, Some("aud")), "96 kbps + sound file");
        assert_eq!(name(5_000_000, Some("HD"), None), "HD (5000 kbps)");
        assert_eq!(name(96_000, None, None), "96 kbps");
        assert_eq!(name(0, None, None), "Default");
        assert_eq!(label(&Variant { has_picture: false, ..variant("a", 96_000, None, None) }, &sound), "Sound only (96 kbps)");
    }
}
