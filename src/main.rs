#![windows_subsystem = "windows"]
use base64::{engine::general_purpose::STANDARD, Engine};
use fltk::{
    app, browser::HoldBrowser, button::Button,
    dialog::{NativeFileChooser, NativeFileChooserType},
    enums::{Align, CallbackTrigger, Color, Font, FrameType, Key, Shortcut}, frame::Frame,
    group::{Flex, Group}, image::{PngImage, SharedImage}, input::{Input, SecretInput}, text::{TextBuffer, TextEditor, WrapMode},
    menu::MenuButton, prelude::*, window::Window,
};
use serde_json::{json, Map, Value};
use std::{cell::RefCell, fs, io::Read, path::{Path, PathBuf}, process::Command, rc::Rc, thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

const BASE: &str = "https://openrouter.ai/api/v1";
// (button, model list with params, modality for /models?output_modalities= which carries image/audio pricing)
const KINDS: [(&str, &str, &str); 3] =
    [("Image", "/images/models", "image"), ("Audio", "/audio/speech/models", "speech"), ("Video", "/videos/models", "video")];
// params we handle ourselves or can't use from a simple form
const SKIP: [&str; 5] = ["n", "stream_format", "timestamp_granularities", "input_references", "separate_tracks"];

// dark palette
const BG: u32 = 0x1e1e2e;
const PANEL: u32 = 0x181825;
const FIELD: u32 = 0x313244;
const TEXT: u32 = 0xcdd6f4;
const MUTED: u32 = 0x7f849c;
const ACCENT: u32 = 0x89b4fa;
const ON_ACCENT: u32 = 0x11111b;
const GOOD: u32 = 0xa6e3a1;
const BAD: u32 = 0xf38ba8;

fn c(hex: u32) -> Color { Color::from_hex(hex) }
fn esc(s: &str) -> String { s.replace('@', "@@") } // '@' starts a symbol in fltk labels

#[derive(Clone)]
enum Msg {
    Kind(usize),
    RefreshModels,
    RefreshCredits,
    Filter,
    Pick,
    Estimate,
    Generate,
    Open,
    Settings,
    AddImages,
    ClearImages,
    Models(usize, Result<Vec<Model>, String>),
    Credits(Result<String, String>),
    Status(String),
    Done(Result<PathBuf, String>),
}

#[derive(Clone)]
struct Model {
    id: String,
    name: String,
    params: Value, // {name: {type, values | min/max}}
    price: String,
    skus: Value, // video per-second prices, Null for image/audio
    slots: Vec<String>, // input files it accepts: "first_frame"/"last_frame" (video), "reference" × max (image), "voice" × max (audio)
}

/// Input files as API content parts, sent inline as base64 data URLs.
fn input_parts(files: &[(PathBuf, String)]) -> Result<Vec<Value>, String> {
    files.iter().map(|(p, role)| {
        let b = STANDARD.encode(fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?);
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if role == "voice" {
            let mime = match ext.as_str() { "mp3" => "mpeg", "m4a" => "mp4", "" => "wav", e => e };
            return Ok(json!({"type": "input_audio", "input_audio": {"data": format!("data:audio/{mime};base64,{b}")}}));
        }
        let mime = match ext.as_str() { "jpg" | "jpeg" => "jpeg", "webp" => "webp", "gif" => "gif", _ => "png" };
        let mut v = json!({"type": "image_url", "image_url": {"url": format!("data:image/{mime};base64,{b}")}});
        if role != "reference" {
            v["frame_type"] = json!(role);
        }
        Ok(v)
    }).collect()
}

#[test]
fn input_parts_build() {
    let p = std::env::temp_dir().join("orgen_test.png");
    fs::write(&p, [137, 80, 78, 71]).unwrap();
    let v = input_parts(&[(p.clone(), "first_frame".into()), (p.with_extension("JPG"), "reference".into())]);
    assert!(v.is_err()); // second file doesn't exist
    let v = input_parts(&[(p.clone(), "first_frame".into()), (p.clone(), "reference".into())]).unwrap();
    assert_eq!(v[0]["image_url"]["url"], "data:image/png;base64,iVBORw==");
    assert_eq!(v[0]["frame_type"], "first_frame");
    assert!(v[1].get("frame_type").is_none());
    let a = p.with_extension("mp3");
    fs::copy(&p, &a).unwrap();
    let v = input_parts(&[(a.clone(), "voice".into())]).unwrap();
    assert_eq!(v[0], json!({"type": "input_audio", "input_audio": {"data": "data:audio/mpeg;base64,iVBORw=="}}));
    let _ = (fs::remove_file(p), fs::remove_file(a));
}

/// Estimated video cost from the per-second SKUs and the chosen options.
fn estimate(skus: &Value, opts: &Map<String, Value>) -> String {
    const SKIP: [&str; 8] = ["input", "reference", "continuation", "minimum", "image", "token", "megapixel", "long"];
    let mut rates: Vec<(&str, f64)> = skus.as_object().into_iter().flatten()
        .filter(|(k, _)| k.contains("second") && !SKIP.iter().any(|w| k.contains(w)))
        .filter_map(|(k, v)| {
            let x = v.as_str().and_then(|s| s.parse::<f64>().ok()).or(v.as_f64())?;
            Some((k.as_str(), if k.starts_with("cents_") { x / 100.0 } else { x }))
        })
        .collect();
    // narrow by each chosen option, but only if some price actually mentions it
    let mut narrow = |want: &dyn Fn(&str) -> bool| {
        if rates.iter().any(|(k, _)| want(k)) {
            rates.retain(|(k, _)| want(k));
        }
    };
    if let Some(r) = opts.get("resolution").and_then(|v| v.as_str()) {
        let r = format!("_{}", r.to_lowercase());
        narrow(&|k| k.ends_with(&r) || k.contains(&format!("{r}_")));
    }
    if let Some(q) = opts.get("quality").and_then(|v| v.as_str()) {
        let q = format!("_{q}");
        narrow(&|k| k.ends_with(&q) || k.contains(&format!("{q}_")));
    }
    let audio = opts.get("generate_audio").and_then(|v| v.as_bool()).unwrap_or(true);
    narrow(&|k| k.contains(if audio { "with_audio" } else { "without_audio" }));
    narrow(&|k| !k.contains(if audio { "without_audio" } else { "with_audio" }));
    if rates.is_empty() {
        return String::new();
    }
    let lo = rates.iter().map(|r| r.1).fold(f64::MAX, f64::min);
    let hi = rates.iter().map(|r| r.1).fold(f64::MIN, f64::max);
    let secs = opts.get("duration").and_then(|v| v.as_f64());
    let f = |x: f64| secs.map_or(format!("{} / sec", usd(x)), |s| usd(x * s));
    let range = if lo == hi { f(lo) } else { format!("{} - {}  (depends on resolution / quality)", f(lo), f(hi)) };
    let hint = if secs.is_none() { "  ·  choose a duration for a total" } else { "" };
    format!("Estimated total  ≈ {range}{hint}")
}

#[test]
fn video_estimate() {
    let flux = json!({"cents_per_second_output_low_720p": "10", "cents_per_second_output_high_720p": "12",
        "cents_per_second_output_low_1080p": "20", "cents_per_second_reference_low_720p": "11"});
    let o = |v: Value| v.as_object().unwrap().clone();
    assert_eq!(estimate(&flux, &o(json!({"resolution": "720p", "quality": "low", "duration": 10}))), "Estimated total  ≈ $1.00");
    assert_eq!(estimate(&flux, &o(json!({"resolution": "720p", "duration": 5}))),
        "Estimated total  ≈ $0.50 - $0.60  (depends on resolution / quality)");
    let wan = json!({"duration_seconds_720p": "0.1", "duration_seconds_with_audio_720p": "0.15", "input_video_seconds_720p": "0.1"});
    assert_eq!(estimate(&wan, &o(json!({"resolution": "720p", "duration": 4}))), "Estimated total  ≈ $0.60");
    assert_eq!(estimate(&wan, &o(json!({"generate_audio": false, "resolution": "720p"}))),
        "Estimated total  ≈ $0.10 / sec  ·  choose a duration for a total");
    assert_eq!(estimate(&Value::Null, &Map::new()), "");
}

fn usd(x: f64) -> String {
    let s = format!("{x:.4}");
    let (int, dec) = s.split_once('.').unwrap();
    let dec = dec.trim_end_matches('0');
    format!("${int}.{dec:0<2}")
}

/// Human-readable price line. Video: `pricing_skus` (per second); image/audio: `pricing` (per token).
fn price_text(p: &Value, video: bool) -> String {
    let mut parts = vec![];
    for (k, v) in p.as_object().into_iter().flatten() {
        let Some(x) = v.as_str().and_then(|s| s.parse::<f64>().ok()).or(v.as_f64()) else { continue };
        if x <= 0.0 {
            continue;
        }
        if video {
            // only what the output costs; inputs/references aren't used by this app
            if ["input", "reference", "continuation", "minimum", "image"].iter().any(|w| k.contains(w)) {
                continue;
            }
            let d = if k.starts_with("cents_") { x / 100.0 } else { x };
            let (d, unit) = if k.contains("token") {
                (d * 1e6, "/ 1M tokens")
            } else if k.contains("megapixel") {
                (d, "/ MP·sec")
            } else if k.contains("second") {
                (d, "/ sec")
            } else {
                (d, "")
            };
            let mut name = k.clone();
            for w in ["cents_per_second_output", "cents_per_video_output_second", "cents_per_megapixel_second",
                      "cents_per_second", "duration_seconds", "video_tokens", "cents_per"] {
                name = name.replace(w, "");
            }
            parts.push(format!("{} {} {unit}", name.replace('_', " ").trim(), usd(d)).trim().to_string());
        } else {
            let name = match k.as_str() {
                "prompt" => "input",
                "completion" => "output",
                "image_output" => "image output",
                "audio" => "audio",
                _ => continue,
            };
            parts.push(format!("{name} {} / 1M tokens", usd(x * 1e6)));
        }
    }
    parts.join("   ·   ")
}

#[test]
fn price_formats() {
    assert_eq!(usd(0.1), "$0.10");
    assert_eq!(usd(0.068), "$0.068");
    assert_eq!(usd(30.0), "$30.00");
    let v = json!({"cents_per_second_output_low_720p": "10", "cents_per_second_reference_low_720p": "11", "duration_seconds_1080p": "0.28"});
    assert_eq!(price_text(&v, true), "low 720p $0.10 / sec   ·   1080p $0.28 / sec");
    let p = json!({"prompt": "0.0000015", "completion": "0", "image_output": "0.00003", "web_search": "0.014"});
    assert_eq!(price_text(&p, false), "image output $30.00 / 1M tokens   ·   input $1.50 / 1M tokens");
}

/// One generated form field for a model parameter.
enum Param {
    Pick(String, MenuButton, Vec<Value>, bool), // bool: first entry is "default" (send nothing)
    Num(String, Input, bool),                   // bool: integer
    Text(String, Input),
}

#[derive(Clone)]
struct Api {
    key: String,
    out: PathBuf, // where generated files go
}

impl Api {
    fn call(&self, method: &str, url: &str, body: Option<Value>) -> Result<ureq::Response, String> {
        let url = if url.starts_with("http") { url.to_string() } else { format!("{BASE}{url}") };
        let r = ureq::request(method, &url).set("Authorization", &format!("Bearer {}", self.key.trim()));
        let res = match body {
            Some(b) => r.send_json(b),
            None => r.call(),
        };
        match res {
            Ok(r) => Ok(r),
            Err(ureq::Error::Status(code, resp)) => {
                let t = resp.into_string().unwrap_or_default();
                let msg = serde_json::from_str::<Value>(&t).ok()
                    .and_then(|v| v["error"]["message"].as_str().map(String::from))
                    .unwrap_or(t);
                Err(format!("HTTP {code}: {msg}"))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn json(&self, method: &str, url: &str, body: Option<Value>) -> Result<Value, String> {
        self.call(method, url, body)?.into_json().map_err(|e| e.to_string())
    }

    fn bytes(&self, method: &str, url: &str, body: Option<Value>) -> Result<Vec<u8>, String> {
        let mut v = vec![];
        self.call(method, url, body)?.into_reader().read_to_end(&mut v).map_err(|e| e.to_string())?;
        Ok(v)
    }

    fn models(&self, kind: usize) -> Result<Vec<Model>, String> {
        let (_, path, modality) = KINDS[kind];
        let video = modality == "video";
        // image/audio prices only live in the general model list: fetch both lists at once
        let (v, p) = thread::scope(|sc| {
            let p = sc.spawn(|| if video { Value::Null } else {
                self.json("GET", &format!("/models?output_modalities={modality}"), None).unwrap_or_default()
            });
            (self.json("GET", path, None), p.join().unwrap_or_default())
        });
        let v = v?;
        let pricing: std::collections::HashMap<String, Value> = p["data"].as_array().into_iter().flatten()
            .filter_map(|m| Some((m["id"].as_str()?.to_string(), m["pricing"].clone()))).collect();
        let mut out: Vec<Model> = v["data"].as_array().ok_or_else(|| format!("unexpected: {v}"))?
            .iter().filter_map(|m| {
                let id = m["id"].as_str()?.to_string();
                let price = if video { price_text(&m["pricing_skus"], true) } else { price_text(&pricing.get(&id).cloned().unwrap_or_default(), false) };
                let slots = if video {
                    m["supported_frame_images"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect()
                } else {
                    // speech: voice-cloning samples; image: reference images
                    let (input, role) = if modality == "speech" { ("audio", "voice") } else { ("image", "reference") };
                    let refs = m["input_modalities"].as_array().into_iter().flatten()
                        .find(|i| i["type"] == input).and_then(|i| i["supported_inputs"]["references"]["max"].as_u64()).unwrap_or(0);
                    vec![role.to_string(); refs as usize]
                };
                Some(Model {
                    name: m["name"].as_str().unwrap_or("").to_string(),
                    params: m["output_modalities"][0]["supported_parameters"].clone(),
                    price,
                    skus: if video { m["pricing_skus"].clone() } else { Value::Null },
                    slots,
                    id,
                })
            }).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    fn credits(&self) -> Result<String, String> {
        if let Ok(v) = self.json("GET", "/credits", None) {
            let left = v["data"]["total_credits"].as_f64().unwrap_or(0.0) - v["data"]["total_usage"].as_f64().unwrap_or(0.0);
            return Ok(format!("${left:.2} left"));
        }
        // fallback for keys that can't read /credits
        let v = self.json("GET", "/key", None)?;
        Ok(match v["data"]["limit_remaining"].as_f64() {
            Some(r) => format!("${r:.2} left"),
            None => "No limit".into(),
        })
    }

    fn image(&self, body: Map<String, Value>) -> Result<PathBuf, String> {
        let v = self.json("POST", "/images", Some(Value::Object(body)))?;
        let d = &v["data"][0];
        let b64 = d["b64_json"].as_str().ok_or_else(|| format!("no image in response: {v}"))?;
        let ext = d["media_type"].as_str().and_then(|m| m.strip_prefix("image/")).unwrap_or("png").replace("jpeg", "jpg");
        self.save(&STANDARD.decode(b64).map_err(|e| e.to_string())?, &ext)
    }

    fn speech(&self, mut body: Map<String, Value>) -> Result<PathBuf, String> {
        if let Some(p) = body.remove("prompt") {
            body.insert("input".into(), p);
        }
        let ext = body.entry("response_format").or_insert(json!("mp3")).as_str().unwrap_or("mp3").to_string();
        self.save(&self.bytes("POST", "/audio/speech", Some(Value::Object(body)))?, &ext)
    }

    fn video(&self, body: Map<String, Value>, s: &app::Sender<Msg>) -> Result<PathBuf, String> {
        let v = self.json("POST", "/videos", Some(Value::Object(body)))?;
        let poll = v["polling_url"].as_str().ok_or_else(|| format!("unexpected: {v}"))?.to_string();
        let t0 = Instant::now();
        loop {
            thread::sleep(Duration::from_secs(10));
            let v = self.json("GET", &poll, None)?;
            let st = v["status"].as_str().unwrap_or("?");
            s.send(Msg::Status(format!("Rendering video ({st})  ·  {}s", t0.elapsed().as_secs())));
            match st {
                "pending" | "in_progress" => {}
                "completed" => {
                    let url = v["unsigned_urls"][0].as_str().ok_or_else(|| format!("no video url: {v}"))?;
                    return self.save(&self.bytes("GET", url, None)?, "mp4");
                }
                _ => return Err(format!("video {st}: {}", v["error"])),
            }
        }
    }

    fn save(&self, b: &[u8], ext: &str) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.out).map_err(|e| format!("{}: {e}", self.out.display()))?;
        let p = self.out.join(format!("{}.{ext}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()));
        fs::write(&p, b).map_err(|e| e.to_string())?;
        Ok(p)
    }
}

fn open_file(p: &Path) {
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(p).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(p).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(p).spawn();
}

// ponytail: settings are plain text files in the user config dir (0600 on unix); use the OS keyring if that matters
fn cfg_path(name: &str) -> PathBuf {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("XDG_CONFIG_HOME")).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_default();
    base.join("orgen").join(name)
}

fn load_cfg(name: &str) -> Option<String> {
    fs::read_to_string(cfg_path(name)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Model lists are cached on disk so they show instantly at startup; refreshed in the background.
fn save_models(kind: usize, ms: &[Model]) {
    let v: Vec<Value> = ms.iter()
        .map(|m| json!({"id": m.id, "name": m.name, "params": m.params, "price": m.price, "skus": m.skus, "slots": m.slots}))
        .collect();
    store_cfg(&format!("models_{}.json", KINDS[kind].2), &Value::Array(v).to_string());
}

fn load_models(kind: usize) -> Option<Vec<Model>> {
    let v: Value = serde_json::from_str(&load_cfg(&format!("models_{}.json", KINDS[kind].2))?).ok()?;
    v.as_array()?.iter().map(|m| Some(Model {
        id: m["id"].as_str()?.to_string(),
        name: m["name"].as_str().unwrap_or("").to_string(),
        params: m["params"].clone(),
        price: m["price"].as_str().unwrap_or("").to_string(),
        skus: m["skus"].clone(),
        slots: m["slots"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect(),
    })).collect()
}

fn store_cfg(name: &str, val: &str) {
    let p = cfg_path(name);
    let _ = fs::create_dir_all(p.parent().unwrap());
    let _ = fs::write(&p, val);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
    }
}

fn default_out() -> PathBuf {
    std::env::current_dir().unwrap_or_default().join("out")
}

fn btn<B: ButtonExt + WidgetBase>(mut b: B, bg: u32, fg: u32) -> B {
    b.set_frame(FrameType::RFlatBox);
    b.set_down_frame(FrameType::RFlatBox);
    b.set_color(c(bg));
    b.set_selection_color(c(ACCENT));
    b.set_label_color(c(fg));
    b.clear_visible_focus();
    b
}

/// Text label; pass zero geometry when a Flex lays it out.
fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, color: u32) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    f.set_label_color(c(color));
    f.set_align(Align::Left | Align::Inside | Align::Wrap | Align::Clip);
    f
}

fn field<I: InputExt + WidgetBase>(mut i: I) -> I {
    i.set_frame(FrameType::FlatBox);
    i.set_color(c(FIELD));
    i.set_text_color(c(TEXT));
    i.set_text_size(15);
    i.set_cursor_color(c(ACCENT));
    i
}

/// Modal setup screen. Returns the validated key and output folder, or None if cancelled.
fn setup(key: &str, out: &Path, first_run: bool) -> Option<(String, PathBuf)> {
    let mut w = Window::default().with_size(560, 380).center_screen().with_label("Setup · orgen");
    w.set_color(c(BG));
    w.set_icon(Some(app_icon()));
    let mut t = label(32, 26, 496, 34, if first_run { "Welcome to orgen" } else { "Settings" }, 24, TEXT);
    t.set_label_font(Font::HelveticaBold);
    label(32, 64, 496, 40, "Paste your OpenRouter API key. Create one at openrouter.ai/keys", 14, MUTED);
    label(32, 108, 496, 20, "API KEY", 11, MUTED);
    let mut inp = field(SecretInput::new(32, 130, 496, 38, None));
    inp.set_value(key);
    label(32, 184, 496, 20, "SAVE GENERATED FILES TO", 11, MUTED);
    let mut dir = field(Input::new(32, 206, 380, 38, None));
    dir.set_value(&out.display().to_string());
    let mut browse = btn(Button::new(420, 206, 108, 38, "Browse..."), FIELD, TEXT);
    let mut st = label(32, 252, 496, 44, "", 13, BAD);
    let mut cancel = btn(Button::new(302, 314, 110, 38, if first_run { "Quit" } else { "Cancel" }), FIELD, TEXT);
    let mut save = btn(Button::new(418, 314, 110, 38, "Save"), ACCENT, ON_ACCENT);
    save.set_shortcut(Shortcut::None | Key::Enter);
    save.set_label_font(Font::HelveticaBold);
    w.end();
    w.make_modal(true);
    w.show();
    let _ = inp.take_focus();

    browse.set_callback({
        let mut dir = dir.clone();
        move |_| {
            let mut fc = NativeFileChooser::new(NativeFileChooserType::BrowseDir);
            let _ = fc.set_directory(&dir.value());
            fc.show();
            let p = fc.filename();
            if !p.as_os_str().is_empty() {
                dir.set_value(&p.display().to_string());
            }
        }
    });
    let out: Rc<RefCell<Option<Option<(String, PathBuf)>>>> = Rc::default();
    cancel.set_callback({ let out = out.clone(); move |_| *out.borrow_mut() = Some(None) });
    save.set_callback({
        let (out, inp, dir) = (out.clone(), inp.clone(), dir.clone());
        move |_| {
            let k = inp.value().trim().to_string();
            let d = PathBuf::from(dir.value().trim());
            if let Err(e) = fs::create_dir_all(&d) {
                st.set_label_color(c(BAD));
                st.set_label(&esc(&format!("Can't use that folder: {e}")));
                return;
            }
            st.set_label_color(c(MUTED));
            st.set_label("Checking key...");
            app::flush();
            // ponytail: blocking check, fine for a sub-second call on a modal dialog
            match (Api { key: k.clone(), out: d.clone() }).json("GET", "/key", None) {
                Ok(_) => *out.borrow_mut() = Some(Some((k, d))),
                Err(e) => { st.set_label_color(c(BAD)); st.set_label(&esc(&e)); }
            }
        }
    });
    while w.shown() && out.borrow().is_none() {
        app::wait();
    }
    w.hide();
    let r = out.borrow_mut().take().flatten();
    r
}

/// Flat dark dropdown; its label shows the current pick (fltk's Choice draws a light arrow box under Gleam).
fn dropdown(x: i32, y: i32, w: i32, h: i32, s: app::Sender<Msg>) -> MenuButton {
    let mut m = MenuButton::new(x, y, w, h, None);
    m.set_frame(FrameType::RFlatBox);
    m.set_down_frame(FrameType::RFlatBox);
    m.set_color(c(FIELD));
    m.set_label_color(c(TEXT));
    m.set_text_color(c(TEXT));
    m.set_selection_color(c(ACCENT));
    m.set_text_size(14);
    m.set_label_size(14);
    m.set_align(Align::Left | Align::Inside | Align::Clip);
    m.clear_visible_focus();
    m.set_callback(move |m| {
        show_pick(m);
        s.send(Msg::Estimate);
    });
    m
}

fn show_pick(m: &mut MenuButton) {
    let t = m.choice().unwrap_or_default();
    m.set_label(&format!("  {}", esc(&t)));
}

/// Rebuild the parameter form inside `g` from a model's supported_parameters.
fn build_params(g: &mut Group, params: &Value, empty_hint: &str, s: app::Sender<Msg>) -> Vec<Param> {
    let input = |x, y, w| {
        let mut i = field(Input::new(x, y, w, 32, None));
        i.set_trigger(CallbackTrigger::Changed);
        i.emit(s, Msg::Estimate);
        i
    };
    g.clear();
    g.begin();
    let cw = (g.w() - 3 * 8) / 4; // 4 columns, 8px gaps
    let mut out = vec![];
    for (name, spec) in params.as_object().into_iter().flatten().filter(|(n, _)| !SKIP.contains(&n.as_str())) {
        let i = out.len() as i32;
        if i == 8 {
            break; // ponytail: 2 rows of 4 fit the layout; add a scroll area if a model ever needs more
        }
        let (x, y) = (g.x() + (i % 4) * (cw + 8), g.y() + (i / 4) * 58);
        let t = spec["type"].as_str().unwrap_or("");
        let range = match (spec["min"].as_f64(), spec["max"].as_f64()) {
            (Some(a), Some(b)) => format!("  ({a} - {b})"),
            _ => String::new(),
        };
        let unit = if name == "duration" { "  (SECONDS)" } else { "" };
        label(x, y, cw, 18, &format!("{}{unit}{range}", name.replace('_', " ").to_uppercase()), 11, MUTED);
        let vals: Vec<Value> = match spec["values"].as_array() {
            Some(v) => v.clone(),
            None if t == "boolean" => vec![json!(true), json!(false)],
            None => vec![],
        };
        out.push(if !vals.is_empty() {
            // voice / response_format have no sensible "let the server decide"
            let has_default = name != "voice" && name != "response_format";
            let mut ch = dropdown(x, y + 20, cw, 32, s);
            if has_default {
                ch.add_choice("default");
            }
            for v in &vals {
                ch.add_choice(&v.as_str().map(String::from).unwrap_or(v.to_string()).replace('/', "\\/"));
            }
            let pre = if name == "response_format" { vals.iter().position(|v| v == "mp3").unwrap_or(0) } else { 0 };
            ch.set_value(pre as i32);
            show_pick(&mut ch);
            Param::Pick(name.clone(), ch, vals, has_default)
        } else if t == "range" || t == "integer" {
            let int = t == "integer" || (spec["min"].is_i64() && spec["max"].is_i64());
            Param::Num(name.clone(), input(x, y + 20, cw), int)
        } else {
            Param::Text(name.clone(), input(x, y + 20, cw))
        });
    }
    if out.is_empty() {
        label(g.x(), g.y(), g.w(), 32, empty_hint, 13, MUTED);
    }
    g.end();
    Group::set_current(None::<&Group>);
    g.redraw();
    out
}

/// Size the parameter area to the rows it uses, so no empty gap is left below it.
fn fit_params(main: &mut Flex, g: &mut Group, n: usize) {
    let rows = (n as i32 + 3) / 4;
    let h = if rows == 0 { 32 } else { rows * 58 - 6 };
    g.make_resizable(false); // keep the freshly placed fields where they are
    main.fixed(g, h);
    main.layout();
    g.make_resizable(true); // later window resizes stretch the fields again
    main.redraw();
}

/// Re-lay the main column after a row is shown or hidden, without moving the param fields.
fn relayout(main: &mut Flex, g: &mut Group) {
    g.make_resizable(false);
    main.layout();
    g.make_resizable(true);
    main.redraw();
}

/// "first frame: a.png  ·  last frame: (optional)" for video, "2 / 14 reference images  a.png, b.png" for image,
/// "1 / 3 voice samples  me.wav" for audio.
fn img_text(imgs: &[(PathBuf, String)], slots: &[String]) -> String {
    let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().to_string();
    if let Some(what) = match slots.first().map(String::as_str) {
        None | Some("reference") => Some("reference images"),
        Some("voice") => Some("voice samples"),
        _ => None,
    } {
        let names: Vec<String> = imgs.iter().map(|(p, _)| name(p)).collect();
        return format!("{} / {} {what}  {}", imgs.len(), slots.len(), names.join(", "));
    }
    slots.iter().enumerate().map(|(i, s)| {
        format!("{}: {}", s.replace('_', " "), imgs.get(i).map_or("(optional)".into(), |(p, _)| name(p)))
    }).collect::<Vec<_>>().join("   ·   ")
}

/// Read the form into request fields; empty / "default" fields are left out.
fn collect(params: &[Param]) -> Result<Map<String, Value>, String> {
    let mut m = Map::new();
    for p in params {
        match p {
            Param::Pick(n, ch, vals, has_default) => {
                let i = ch.value() - *has_default as i32;
                if i >= 0 {
                    m.insert(n.clone(), vals[i as usize].clone());
                }
            }
            Param::Num(n, inp, int) => {
                let s = inp.value();
                if s.trim().is_empty() {
                    continue;
                }
                let f: f64 = s.trim().parse().map_err(|_| format!("{n} must be a number"))?;
                m.insert(n.clone(), if *int { json!(f as i64) } else { json!(f) });
            }
            Param::Text(n, inp) => {
                if !inp.value().trim().is_empty() {
                    m.insert(n.clone(), json!(inp.value().trim()));
                }
            }
        }
    }
    Ok(m)
}

/// Fill the list with models matching every word of `q` (in id or name); returns their indexes.
fn fill(b: &mut HoldBrowser, models: &[Model], q: &str, sel: &Option<String>) -> Vec<usize> {
    let q = q.to_lowercase();
    let shown: Vec<usize> = (0..models.len())
        .filter(|&i| {
            let hay = format!("{} {}", models[i].id, models[i].name).to_lowercase();
            q.split_whitespace().all(|w| hay.contains(w))
        })
        .collect();
    b.clear();
    for (row, &i) in shown.iter().enumerate() {
        b.add(&format!("  {}", models[i].id));
        if sel.as_deref() == Some(&models[i].id) {
            b.select(row as i32 + 1);
        }
    }
    shown
}

fn main() {
    let app = app::App::default().with_scheme(app::Scheme::Gleam);
    let (r, g, b) = Color::from_hex(BG).to_rgb(); app::background(r, g, b);
    let (r, g, b) = Color::from_hex(FIELD).to_rgb(); app::background2(r, g, b);
    let (r, g, b) = Color::from_hex(TEXT).to_rgb(); app::foreground(r, g, b);
    let (r, g, b) = Color::from_hex(ACCENT).to_rgb(); app::set_selection_color(r, g, b);
    app::set_visible_focus(false);
    app::set_font_size(14);
    #[cfg(windows)]
    {
        Font::set_font(Font::Helvetica, "Segoe UI");
        Font::set_font(Font::HelveticaBold, "Segoe UI Semibold");
    }

    let mut key = load_cfg("api_key").or_else(|| std::env::var("OPENROUTER_API_KEY").ok()).unwrap_or_default();
    let mut out = load_cfg("out_dir").map(PathBuf::from).unwrap_or_else(default_out);
    if key.is_empty() {
        match setup("", &out, true) {
            Some((k, d)) => {
                store_cfg("api_key", &k);
                store_cfg("out_dir", &d.display().to_string());
                (key, out) = (k, d);
            }
            None => return,
        }
    }

    let (s, rx) = app::channel::<Msg>();
    let mut win = Window::default().with_size(1100, 820).center_screen().with_label("orgen");
    win.set_color(c(BG));
    win.set_icon(Some(app_icon()));
    let mut root = Flex::default_fill().column();
    root.set_pad(0);

    // header
    let mut hdr = Flex::default().row();
    hdr.set_frame(FrameType::FlatBox);
    hdr.set_color(c(PANEL));
    hdr.set_margins(20, 14, 20, 14);
    hdr.set_pad(8);
    let mut logo = label(0, 0, 0, 0, "@>", 22, ACCENT);
    logo.set_align(Align::Center | Align::Inside);
    hdr.fixed(&logo, 30);
    let mut title = label(0, 0, 0, 0, "orgen", 22, TEXT);
    title.set_label_font(Font::HelveticaBold);
    let mut credits = Frame::default().with_label("...");
    credits.set_frame(FrameType::RFlatBox);
    credits.set_color(c(FIELD));
    credits.set_label_color(c(GOOD));
    credits.set_label_font(Font::HelveticaBold);
    hdr.fixed(&credits, 150);
    let mut b = btn(Button::default().with_label("@reload"), FIELD, TEXT);
    b.emit(s, Msg::RefreshCredits);
    hdr.fixed(&b, 40);
    let mut b = btn(Button::default().with_label("Settings"), FIELD, TEXT);
    b.emit(s, Msg::Settings);
    hdr.fixed(&b, 90);
    hdr.end();
    root.fixed(&hdr, 64);

    let mut body = Flex::default().row();
    body.set_pad(0);

    // sidebar
    let mut side = Flex::default().column();
    side.set_frame(FrameType::FlatBox);
    side.set_color(c(PANEL));
    side.set_margins(24, 16, 24, 16);
    side.set_pad(6);
    let l = label(0, 0, 0, 0, "CREATE", 11, MUTED);
    side.fixed(&l, 18);
    let mut krow = Flex::default().row();
    krow.set_pad(8);
    let mut kinds: Vec<Button> = KINDS.iter().enumerate().map(|(i, (name, _, _))| {
        let mut b = btn(Button::default().with_label(name), FIELD, TEXT);
        b.set_label_size(15);
        b.emit(s, Msg::Kind(i));
        b
    }).collect();
    krow.end();
    side.fixed(&krow, 40);
    let gap = Frame::default();
    side.fixed(&gap, 8);
    let l = label(0, 0, 0, 0, "SEARCH MODELS", 11, MUTED);
    side.fixed(&l, 18);
    let mut search = field(Input::default());
    search.set_trigger(CallbackTrigger::Changed);
    search.emit(s, Msg::Filter);
    side.fixed(&search, 38);
    let mut count = label(0, 0, 0, 0, "", 12, MUTED);
    side.fixed(&count, 22);
    let mut list = HoldBrowser::default();
    list.set_frame(FrameType::FlatBox);
    list.set_color(c(FIELD));
    list.set_selection_color(c(ACCENT));
    list.set_text_size(14);
    list.set_scrollbar_size(8);
    for mut sb in [list.scrollbar(), list.hscrollbar()] {
        sb.set_frame(FrameType::FlatBox);
        sb.set_color(c(FIELD));
        sb.set_selection_color(c(MUTED));
    }
    list.emit(s, Msg::Pick);
    let mut b = btn(Button::default().with_label("Reload models"), FIELD, TEXT);
    b.emit(s, Msg::RefreshModels);
    side.fixed(&b, 36);
    side.end();
    body.fixed(&side, 340);

    // main area
    let mut main = Flex::default().column();
    main.set_frame(FrameType::FlatBox); // paint its background so relayouts leave no stale pixels
    main.set_color(c(BG));
    main.set_margins(24, 16, 24, 16);
    main.set_pad(6);
    let l = label(0, 0, 0, 0, "PROMPT", 11, MUTED);
    main.fixed(&l, 18);
    let pbuf = TextBuffer::default();
    let mut prompt = TextEditor::default();
    prompt.set_buffer(pbuf.clone());
    prompt.wrap_mode(WrapMode::AtBounds, 0);
    prompt.set_frame(FrameType::FlatBox);
    prompt.set_color(c(FIELD));
    prompt.set_text_color(c(TEXT));
    prompt.set_text_size(15);
    prompt.set_cursor_color(c(ACCENT));
    prompt.set_selection_color(c(ACCENT));
    prompt.set_scrollbar_size(10);
    main.fixed(&prompt, 130);
    let mut irow = Flex::default().row();
    irow.set_pad(8);
    let mut add_img = btn(Button::default().with_label("Add image..."), FIELD, TEXT);
    add_img.emit(s, Msg::AddImages);
    irow.fixed(&add_img, 120);
    let mut img_lbl = label(0, 0, 0, 0, "", 13, MUTED);
    let mut b = btn(Button::default().with_label("Clear"), FIELD, TEXT);
    b.emit(s, Msg::ClearImages);
    irow.fixed(&b, 70);
    irow.end();
    main.fixed(&irow, 32);
    irow.hide(); // shown only for models that take input images
    let mut row = Flex::default().row();
    row.set_pad(8);
    let mut model_lbl = label(0, 0, 0, 0, "Pick a model from the list", 14, MUTED);
    let mut gen = btn(Button::default().with_label("Generate  @>"), ACCENT, ON_ACCENT);
    gen.set_label_font(Font::HelveticaBold);
    gen.set_label_size(15);
    gen.emit(s, Msg::Generate);
    row.fixed(&gen, 130);
    row.end();
    main.fixed(&row, 44);
    let mut cost = label(0, 0, 0, 0, "", 12, GOOD);
    main.fixed(&cost, 34);
    let mut est = label(0, 0, 0, 0, "", 14, ACCENT);
    est.set_label_font(Font::HelveticaBold);
    main.fixed(&est, 22);
    est.hide(); // shown only when there is an estimate (video)
    let l = label(0, 0, 0, 0, "PARAMETERS", 11, MUTED);
    main.fixed(&l, 18);
    let mut pgroup = Group::default();
    pgroup.end();
    main.fixed(&pgroup, 32);
    let mut status = label(0, 0, 0, 0, "", 13, MUTED);
    status.set_frame(FrameType::FlatBox);
    status.set_color(c(BG));
    main.fixed(&status, 28);
    let mut preview = Frame::default().with_label("Your creation will appear here");
    preview.set_frame(FrameType::RFlatBox);
    preview.set_color(c(PANEL));
    preview.set_label_color(c(MUTED));
    preview.set_label_size(16);
    let mut brow = Flex::default().row();
    brow.set_pad(8);
    let mut path_lbl = label(0, 0, 0, 0, "", 12, MUTED);
    let mut b = btn(Button::default().with_label("Open file"), FIELD, TEXT);
    b.emit(s, Msg::Open);
    brow.fixed(&b, 120);
    brow.end();
    main.fixed(&brow, 36);
    main.end();
    body.end();
    root.end();
    win.end();
    win.resizable(&root);
    win.size_range(900, 700, 0, 0);
    win.show();

    // keep the shown image fitted to the preview as the window resizes
    let img: Rc<RefCell<Option<SharedImage>>> = Rc::default();
    preview.resize_callback({
        let img = img.clone();
        move |f, _, _, w, h| {
            if let Some(i) = img.borrow_mut().as_mut() {
                i.scale(w - 16, h - 16, true, true);
                f.set_image(Some(i.clone()));
            }
        }
    });

    let mut kind = 0usize;
    let mut models: Vec<Model> = vec![];
    let mut cache: [Option<Vec<Model>>; 3] = [0, 1, 2].map(load_models); // per kind, from disk
    let mut fetched = [false; 3]; // refreshed from the network this session
    let mut shown: Vec<usize> = vec![];
    let mut params: Vec<Param> = vec![];
    let mut skus = Value::Null; // selected video model's per-second prices
    let mut sel: Option<String> = None;
    let mut slots: Vec<String> = vec![]; // selected model's input-image roles
    let mut imgs: Vec<(PathBuf, String)> = vec![]; // chosen input images with their role, in slot order
    let mut last: Option<PathBuf> = None;
    s.send(Msg::Kind(0));
    s.send(Msg::RefreshCredits);

    while app.wait() {
        let Some(msg) = rx.recv() else { continue };
        let api = Api { key: key.clone(), out: out.clone() };
        match msg {
            Msg::Settings => {
                if let Some((k, d)) = setup(&key, &out, false) {
                    store_cfg("api_key", &k);
                    store_cfg("out_dir", &d.display().to_string());
                    (key, out) = (k, d);
                    s.send(Msg::RefreshCredits);
                    s.send(Msg::RefreshModels);
                }
            }
            Msg::RefreshCredits => {
                credits.set_label("...");
                thread::spawn(move || s.send(Msg::Credits(api.credits())));
            }
            Msg::Credits(r) => {
                credits.set_label_color(c(if r.is_ok() { GOOD } else { BAD }));
                credits.set_label(&esc(&r.unwrap_or_else(|_| "unavailable".into())));
            }
            Msg::Kind(k) => {
                kind = k;
                for (i, b) in kinds.iter_mut().enumerate() {
                    b.set_color(c(if i == k { ACCENT } else { FIELD }));
                    b.set_label_color(c(if i == k { ON_ACCENT } else { TEXT }));
                    b.redraw();
                }
                sel = None;
                model_lbl.set_label_color(c(MUTED));
                model_lbl.set_label("Pick a model from the list");
                cost.set_label("");
                skus = Value::Null;
                slots.clear();
                s.send(Msg::ClearImages); // hides the input-image row
                s.send(Msg::Estimate); // hides the estimate row
                params = build_params(&mut pgroup, &Value::Null, "Pick a model to see its options", s);
                fit_params(&mut main, &mut pgroup, params.len());
                match &cache[k] {
                    Some(m) => {
                        models = m.clone();
                        s.send(Msg::Filter);
                        if !fetched[k] {
                            s.send(Msg::RefreshModels); // quietly bring the cached list up to date
                        }
                    }
                    None => {
                        models.clear();
                        list.clear();
                        s.send(Msg::RefreshModels);
                    }
                }
            }
            Msg::RefreshModels => {
                let k = kind;
                fetched[k] = true;
                if cache[k].is_none() {
                    count.set_label("Loading models...");
                }
                thread::spawn(move || s.send(Msg::Models(k, api.models(k))));
            }
            Msg::Models(k, Ok(ms)) => {
                save_models(k, &ms);
                cache[k] = Some(ms.clone());
                if k == kind {
                    models = ms;
                    s.send(Msg::Filter);
                }
            }
            Msg::Models(k, Err(e)) => {
                fetched[k] = false; // try again next time
                if k == kind {
                    count.set_label(&esc(&e));
                }
            }
            Msg::Filter => {
                shown = fill(&mut list, &models, &search.value(), &sel);
                count.set_label(&format!("{} of {} models", shown.len(), models.len()));
            }
            Msg::Pick => {
                if let Some(&i) = shown.get((list.value() - 1).max(0) as usize).filter(|_| list.value() > 0) {
                    let m = &models[i];
                    if sel.as_deref() != Some(&m.id) {
                        model_lbl.set_label_color(c(TEXT));
                        model_lbl.set_label(&esc(&format!("{}   ·   {}", m.name, m.id)));
                        cost.set_label_color(c(if m.price.is_empty() { MUTED } else { GOOD }));
                        cost.set_label(&esc(&if m.price.is_empty() { "Price not listed".into() } else { format!("Cost:  {}", m.price) }));
                        params = build_params(&mut pgroup, &m.params, "No extra options for this model", s);
                        fit_params(&mut main, &mut pgroup, params.len());
                        skus = m.skus.clone();
                        slots = m.slots.clone();
                        s.send(Msg::ClearImages);
                        sel = Some(m.id.clone());
                        s.send(Msg::Estimate);
                    }
                }
            }
            Msg::Estimate => {
                let e = estimate(&skus, &collect(&params).unwrap_or_default());
                est.set_label(&esc(&e));
                if e.is_empty() { est.hide() } else { est.show() }
                relayout(&mut main, &mut pgroup);
            }
            Msg::AddImages | Msg::ClearImages => {
                if matches!(msg, Msg::AddImages) {
                    let mut fc = NativeFileChooser::new(NativeFileChooserType::BrowseMultiFile);
                    fc.set_filter(if kind == 1 { "Audio\t*.{wav,mp3,m4a,ogg,flac}" } else { "Images\t*.{png,jpg,jpeg,webp,gif}" });
                    fc.show();
                    for p in fc.filenames() {
                        if let Some(role) = slots.get(imgs.len()) {
                            imgs.push((p, role.clone()));
                        }
                    }
                } else {
                    imgs.clear();
                }
                add_img.set_label(if kind == 1 { "Add voice..." } else { "Add image..." });
                img_lbl.set_label_color(c(if imgs.is_empty() { MUTED } else { TEXT }));
                img_lbl.set_label(&esc(&img_text(&imgs, &slots)));
                if imgs.len() < slots.len() { add_img.activate() } else { add_img.deactivate() }
                if slots.is_empty() { irow.hide() } else { irow.show() }
                relayout(&mut main, &mut pgroup);
            }
            Msg::Generate => {
                let Some(m) = sel.clone() else {
                    status.set_label("Pick a model first");
                    continue;
                };
                let (p, k) = (pbuf.text(), kind);
                if p.trim().is_empty() {
                    status.set_label("Write a prompt first");
                    continue;
                }
                let mut body = match collect(&params) {
                    Ok(b) => b,
                    Err(e) => {
                        status.set_label_color(c(BAD));
                        status.set_label(&esc(&e));
                        continue;
                    }
                };
                body.insert("model".into(), json!(m));
                body.insert("prompt".into(), json!(p));
                if !imgs.is_empty() {
                    match input_parts(&imgs) {
                        Ok(v) => {
                            if k == 1 {
                                body.remove("voice"); // the sample is the voice; some providers reject both
                            }
                            body.insert(if k == 2 { "frame_images" } else { "input_references" }.into(), json!(v));
                        }
                        Err(e) => {
                            status.set_label_color(c(BAD));
                            status.set_label(&esc(&e));
                            continue;
                        }
                    }
                }
                gen.deactivate();
                status.set_label_color(c(ACCENT));
                status.set_label(&esc(&format!("Generating with {m} ...")));
                *img.borrow_mut() = None;
                preview.set_image(None::<SharedImage>);
                preview.set_label("Working on it ...");
                preview.redraw();
                thread::spawn(move || {
                    let r = match k {
                        0 => api.image(body),
                        1 => api.speech(body),
                        _ => api.video(body, &s),
                    };
                    s.send(Msg::Done(r));
                });
            }
            Msg::Status(t) => status.set_label(&esc(&t)),
            Msg::Done(r) => {
                gen.activate();
                match r {
                    Ok(p) => {
                        status.set_label_color(c(GOOD));
                        status.set_label("Done");
                        path_lbl.set_label(&esc(&p.display().to_string()));
                        match SharedImage::load(&p) {
                            Ok(mut i) => {
                                i.scale(preview.w() - 16, preview.h() - 16, true, true);
                                preview.set_label("");
                                preview.set_image(Some(i.clone()));
                                *img.borrow_mut() = Some(i);
                            }
                            Err(_) => {
                                preview.set_label("Saved - opening in your default player");
                                open_file(&p);
                            }
                        }
                        preview.redraw();
                        last = Some(p);
                        s.send(Msg::RefreshCredits);
                    }
                    Err(e) => {
                        status.set_label_color(c(BAD));
                        status.set_label(&esc(&e));
                        preview.set_label("Something went wrong");
                        preview.redraw();
                    }
                }
            }
            Msg::Open => {
                if let Some(p) = &last {
                    open_file(p);
                }
            }
        }
    }
}

/// Window/taskbar icon (the .exe icon is embedded separately by build.rs).
fn app_icon() -> PngImage {
    PngImage::from_data(include_bytes!("../assets/icon.png")).expect("bundled icon is a valid PNG")
}
