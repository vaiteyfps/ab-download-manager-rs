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
        Some(url) => variants.iter().find(|v| v.url.as_str() == url).ok_or_else(|| error("the chosen quality is no longer offered"))?,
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
    let track = match best(&variants, &audio) {
        Some(best) => load_track(client, request, &best.url, "").await.ok(),
        None => None,
    };
    variants.sort_by_key(|variant| Reverse(variant.bandwidth));
    let offered = variants.iter().map(|variant| VariantInfo { uri: variant.url.to_string(), label: label(variant) }).collect();
    Ok(describe(offered, track.as_ref().map(|track| &track.playlist)))
}

/// What to tell about a stream with these qualities, of which `playlist` was looked at.
fn describe(variants: Vec<VariantInfo>, playlist: Option<&MediaPlaylist>) -> HlsInfo {
    HlsInfo {
        variants,
        duration_secs: playlist.filter(|playlist| playlist.ended).map(MediaPlaylist::duration),
        container: playlist.map_or("ts", MediaPlaylist::container),
        encrypted: playlist.is_some_and(MediaPlaylist::is_encrypted),
    }
}

/// The best quality that has its sound in the video, or just the best.
fn best<'a>(variants: &'a [Variant], audio: &[Rendition]) -> Option<&'a Variant> {
    let with_sound = variants.iter().filter(|variant| separate_sound(variant, audio).is_none());
    with_sound.max_by_key(|variant| variant.bandwidth).or_else(|| variants.iter().max_by_key(|variant| variant.bandwidth))
}

/// Where the sound of a variant is, if it is not in the video itself.
fn separate_sound<'a>(variant: &Variant, audio: &'a [Rendition]) -> Option<&'a Url> {
    let group = variant.audio_group.as_ref()?;
    let offered = || audio.iter().filter(|rendition| rendition.group == *group);
    offered().find(|rendition| rendition.default).or_else(|| offered().next()).map(|rendition| &rendition.url)
}

/// The name of a quality, like "1080p (5000 kbps)".
fn label(variant: &Variant) -> String {
    let kbps = variant.bandwidth / 1000;
    match variant.resolution.as_deref() {
        Some(resolution) => match resolution.split_once('x') {
            Some((_, height)) => format!("{height}p ({kbps} kbps)"),
            None => format!("{resolution} ({kbps} kbps)"),
        },
        None if kbps > 0 => format!("{kbps} kbps"),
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
        assert_eq!(labels, ["1080p (5000 kbps)", "360p (800 kbps)", "1 kbps"], "best first");
        assert!(master.variants[1].uri.ends_with("/low.m3u8"));
        let low = HlsInfo { variants: Vec::new(), duration_secs: Some(6.5), container: "ts", encrypted: true };
        assert_eq!(HlsInfo { variants: Vec::new(), ..master }, low, "the one that would be taken");
        assert_eq!(about("low.m3u8").await, low);
        let live = HlsInfo { variants: Vec::new(), duration_secs: None, container: "mp4", encrypted: false };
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
        Variant { url: address(name), bandwidth, resolution: resolution.map(str::to_owned), audio_group: audio_group.map(str::to_owned) }
    }

    fn rendition(name: &str, group: &str, default: bool) -> Rendition {
        Rendition { group: group.to_owned(), url: address(name), default }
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
    }

    #[test]
    fn separate_sound_is_the_default_or_the_first() {
        let video = variant("video", 1, None, Some("aud"));
        let (german, english) = (rendition("de", "aud", false), rendition("en", "aud", true));
        assert_eq!(separate_sound(&video, &[german, english]), Some(&address("en")));
        assert_eq!(separate_sound(&video, &[rendition("de", "aud", false), rendition("fr", "aud", false)]), Some(&address("de")));
        assert_eq!(separate_sound(&video, &[rendition("fr", "other", true)]), None);
        assert_eq!(separate_sound(&variant("video", 1, None, None), &[rendition("en", "aud", true)]), None);
    }

    #[test]
    fn labels() {
        assert_eq!(label(&variant("a", 5_000_000, Some("1920x1080"), None)), "1080p (5000 kbps)");
        assert_eq!(label(&variant("a", 5_000_000, Some("HD"), None)), "HD (5000 kbps)");
        assert_eq!(label(&variant("a", 96_000, None, None)), "96 kbps");
        assert_eq!(label(&variant("a", 0, None, None)), "Default");
    }
}
