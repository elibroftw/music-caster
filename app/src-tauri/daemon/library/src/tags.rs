use super::message;
use base64::{Engine, engine::general_purpose::STANDARD};
use lofty::{
  config::{ParseOptions, WriteOptions},
  file::{TaggedFile, TaggedFileExt},
  id3::v2::Id3v2Tag,
  mp4::{Atom, AtomData, AtomIdent, Ilst},
  ogg::tag::VorbisComments,
  picture::{Picture, PictureType},
  prelude::*,
  probe::Probe,
  tag::{Tag, TagType},
};
use serde_json::{Value, json};
use std::{fs, io::Seek, path::Path, time::UNIX_EPOCH};

/// Mirrors AUDIO_EXTS. WMA can be streamed even though Lofty cannot edit it.
pub fn is_audio(path: &str) -> bool {
  let path = Path::new(path);
  path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
    matches!(
      s.to_ascii_lowercase().as_str(),
      "mp3" | "mp4" | "mpeg" | "m4a" | "flac" | "aac" | "ogg" | "opus" | "wma" | "wav" | "aiff"
    )
  }) && path.is_file()
}

fn parse(path: &str, with_art: bool) -> Result<TaggedFile, String> {
  if !is_audio(path) {
    return Err("Invalid audio file path".into());
  }
  Probe::open(path)
    .map_err(message)?
    .guess_file_type()
    .map_err(message)?
    .options(ParseOptions::new().read_cover_art(with_art))
    .read()
    .map_err(message)
}

fn picture(file: &TaggedFile) -> Option<&Picture> {
  file
    .tags()
    .iter()
    .find_map(|tag| tag.get_picture_type(PictureType::CoverFront))
    .or_else(|| file.tags().iter().find_map(|tag| tag.pictures().first()))
}

fn mime(pic: &Picture) -> &str {
  pic
    .mime_type()
    .map(|mime| mime.as_str())
    .unwrap_or("image/jpeg")
}

type Artwork = (String, Vec<u8>);

/// Keep embedded artwork separate from the optional folder override. The
/// metadata editor must see the embedded picture even when the player does not.
pub fn cover(path: &str, folder_override: bool) -> Result<Option<Artwork>, String> {
  if !is_audio(path) {
    return Err("Invalid audio file path".into());
  }
  if folder_override {
    for name in ["cover.png", "cover.jpg", "cover.jpeg"] {
      let candidate = Path::new(path).with_file_name(name);
      if let Ok(meta) = candidate.symlink_metadata()
        && meta.is_file()
        && meta.len() <= 16 * 1024 * 1024
        && let Ok(mut file) = fs::File::open(candidate)
        && let Ok(pic) = Picture::from_reader(&mut file)
      {
        return Ok(Some((mime(&pic).into(), pic.into_data())));
      }
    }
  }
  let file = parse(path, true)?;
  Ok(picture(&file).map(|pic| (mime(pic).into(), pic.data().to_vec())))
}

fn explicit(tag: &Tag) -> bool {
  // Vorbis comments have no standard field for this. Keep the names
  // written by Mutagen for FLAC and Ogg, including older RTNG values.
  match tag.tag_type() {
    TagType::VorbisComments => {
      let comments = VorbisComments::from(tag.clone());
      matches!(
        comments
          .get("ITUNESADVISORY")
          .or_else(|| comments.get("RTNG")),
        Some("1" | "4")
      )
    }
    TagType::Id3v2 if tag.get_string(ItemKey::ParentalAdvisory).is_none() => {
      matches!(
        Id3v2Tag::from(tag.clone()).get_user_text("RATING"),
        Some("1" | "4")
      )
    }
    _ => matches!(tag.get_string(ItemKey::ParentalAdvisory), Some("1" | "4")),
  }
}

const TEMPO: AtomIdent<'static> = AtomIdent::Fourcc(*b"tmpo");

// MP4 integer atoms live in Lofty's format-specific companion, whereas its
// generic ItemKey::IntegerBpm conversion only deals with text.
fn tempo(tag: &Tag) -> Option<f64> {
  if let Some(text) = tag
    .get_string(ItemKey::Bpm)
    .or_else(|| tag.get_string(ItemKey::IntegerBpm))
  {
    return text.trim().parse().ok();
  }
  if tag.tag_type() == TagType::Mp4Ilst {
    let ilst = Ilst::from(tag.clone());
    return match ilst.get(&TEMPO)?.data().next()? {
      AtomData::SignedInteger(n) => Some(f64::from(*n)),
      AtomData::UnsignedInteger(n) => Some(f64::from(*n)),
      _ => None,
    };
  }
  None
}

pub fn read(path: &str, with_art: bool) -> Result<Value, String> {
  let modified = fs::metadata(path)
    .and_then(|m| m.modified())
    .map_err(message)?;
  let file = parse(path, with_art)?;
  let empty = Tag::new(file.primary_tag_type());
  let tag = file
    .primary_tag()
    .or_else(|| file.first_tag())
    .unwrap_or(&empty);
  let title = tag.title().unwrap_or_default();
  let artist = tag
    .get_strings(ItemKey::TrackArtist)
    .collect::<Vec<_>>()
    .join(", ");
  let sort_key = if title.is_empty() || artist.is_empty() {
    Path::new(path)
      .file_stem()
      .unwrap_or_default()
      .to_string_lossy()
      .into_owned()
  } else {
    format!("{artist} - {title}")
  }
  .to_lowercase();
  let bpm = tempo(tag).filter(|b| b.is_finite() && *b > 0.0);
  let pic = if with_art { picture(&file) } else { None };
  Ok(json!({
    "title": title, "artist": artist, "album": tag.album().unwrap_or_default(),
    "genre": tag.genre().unwrap_or_default(), "explicit": explicit(tag), "bpm": bpm,
    "track_number": tag.track().map(|n| n.to_string()),
    "track_total": tag.track_total().map(|n| n.to_string()),
    "length": file.properties().duration().as_secs_f64(),
    "art": pic.map(|p| STANDARD.encode(p.data())), "mime": pic.map(mime),
    "time_modified": modified.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64(),
    "sort_key": sort_key
  }))
}

fn update(tag: &mut Tag, data: &Value) -> Result<(), String> {
  for (field, key) in [
    ("title", ItemKey::TrackTitle),
    ("artist", ItemKey::TrackArtist),
    ("album", ItemKey::AlbumTitle),
    ("genre", ItemKey::Genre),
  ] {
    if let Some(value) = data.get(field) {
      let text = value
        .as_str()
        .ok_or_else(|| format!("{field} must be text"))?;
      if text.is_empty() {
        tag.remove_key(key);
      } else {
        tag.insert_text(key, text.into());
      }
    }
  }
  if let Some(track) = data.get("track_number") {
    let text = track.as_str().ok_or("Invalid track number")?.trim();
    tag.remove_track();
    tag.remove_track_total();
    if !text.is_empty() {
      let number = |s: &str| {
        s.parse::<u16>()
          .ok()
          .filter(|n| *n > 0)
          .map(u32::from)
          .ok_or("Expected track number or number/total")
      };
      if let Some((n, total)) = text.split_once('/') {
        tag.set_track(number(n)?);
        tag.set_track_total(number(total)?);
      } else {
        tag.set_track(number(text)?);
      }
    }
  }
  if let Some(bpm) = data.get("bpm") {
    tag.remove_key(ItemKey::Bpm);
    tag.remove_key(ItemKey::IntegerBpm);
    if !bpm.is_null() && bpm != "" {
      let tempo = bpm
        .as_f64()
        .or_else(|| bpm.as_str()?.parse().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .ok_or("BPM must be a positive number or null")?;
      let key = if tag.tag_type() == TagType::VorbisComments {
        ItemKey::Bpm
      } else {
        ItemKey::IntegerBpm
      };
      tag.insert_text(key, tempo.to_string());
    }
  }
  if data["remove_art"] == true {
    while !tag.pictures().is_empty() {
      tag.remove_picture(tag.pictures().len() - 1);
    }
  } else if let Some(art) = data.get("art").filter(|v| !v.is_null()) {
    let bytes = STANDARD
      .decode(art.as_str().ok_or("Expected Base64 artwork")?)
      .map_err(message)?;
    let mut pic = Picture::from_reader(&mut &bytes[..]).map_err(message)?;
    pic.set_pic_type(PictureType::CoverFront);
    tag.remove_picture_type(PictureType::CoverFront);
    if tag.tag_type() == TagType::Mp4Ilst && !tag.pictures().is_empty() {
      tag.set_picture(0, pic);
    } else {
      tag.push_picture(pic);
    }
  }
  Ok(())
}

fn save(file: &mut fs::File, mut tag: Tag, data: &Value) -> Result<(), String> {
  let rating = data
    .get("explicit")
    .map(|v| v.as_bool().ok_or("Invalid explicit flag"))
    .transpose()?
    .map(|flag| u8::from(flag).to_string());
  if let Some(value) = &rating {
    tag.insert_text(ItemKey::ParentalAdvisory, value.clone());
  }
  let options = WriteOptions::default();
  match tag.tag_type() {
    TagType::VorbisComments => {
      let mut comments = VorbisComments::from(tag);
      if let Some(value) = rating {
        comments.insert("ITUNESADVISORY".into(), value.clone());
        comments.insert("RTNG".into(), value);
      }
      comments.save_to(file, options)
    }
    TagType::Id3v2 => {
      let mut id3 = Id3v2Tag::from(tag);
      if let Some(value) = rating {
        id3.insert_user_text("RATING".into(), value);
      }
      id3.save_to(file, options)
    }
    TagType::Mp4Ilst if data.get("bpm").is_some() => {
      let bpm = tag
        .get_string(ItemKey::IntegerBpm)
        .and_then(|s| s.parse::<f64>().ok());
      tag.remove_key(ItemKey::IntegerBpm);
      let mut ilst = Ilst::from(tag);
      let _ = ilst.remove(&TEMPO);
      if let Some(value) = bpm {
        let rounded = value.round();
        if !(1.0..=65535.0).contains(&rounded) {
          return Err("BPM out of range for MP4".into());
        }
        ilst.insert(Atom::new(TEMPO, AtomData::SignedInteger(rounded as i32)));
      }
      ilst.save_to(file, options)
    }
    _ => tag.save_to(file, options),
  }
  .map_err(message)
}

pub(super) fn edit_file(path: &str, data: &Value) -> Result<Value, String> {
  let original = fs::symlink_metadata(path).map_err(message)?;
  if !original.is_file() || original.permissions().readonly() {
    return Err("Expected a writable, regular audio file".into());
  }
  let mut parsed = parse(path, true)?;
  let kind = parsed.primary_tag_type();
  let mut tag = parsed.remove(kind).unwrap_or_else(|| Tag::new(kind));
  update(&mut tag, data)?;

  // Never let a partially written tag or an unsupported format damage the
  // original. Use the same directory so persist is an atomic rename.
  let source = Path::new(path);
  let mut tmp = tempfile::Builder::new()
    .suffix(&format!(
      ".{}",
      source.extension().unwrap().to_string_lossy()
    ))
    .tempfile_in(source.parent().ok_or("Expected a file path")?)
    .map_err(message)?;
  let file = tmp.as_file_mut();
  std::io::copy(&mut fs::File::open(path).map_err(message)?, file).map_err(message)?;
  file.rewind().map_err(message)?;
  save(file, tag, data)?;
  file
    .set_permissions(original.permissions())
    .map_err(message)?;
  file.sync_all().map_err(message)?;
  parse(
    tmp.path().to_str().ok_or("Non-Unicode temporary path")?,
    false,
  )?;
  let current = fs::symlink_metadata(path).map_err(message)?;
  if !current.is_file()
    || current.len() != original.len()
    || current.modified().map_err(message)? != original.modified().map_err(message)?
  {
    return Err("File changed while editing tags".into());
  }
  tmp.persist(path).map_err(message)?;
  read(path, true)
}
