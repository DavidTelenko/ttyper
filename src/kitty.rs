use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use flate2::{write::ZlibEncoder, Compression};
use fontdue::{Font, FontSettings};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Span,
};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const KITTY_IMAGE_ID_A: u32 = 42;
const KITTY_IMAGE_ID_B: u32 = 43;
const KITTY_PLACEMENT_ID: u32 = 1;
const KITTY_CHUNK_SIZE: usize = 4096;
const MARGIN_COLS: isize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct TerminalPalette {
    pub fg: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

impl Default for TerminalPalette {
    fn default() -> Self {
        Self {
            fg: [230, 230, 230],
            ansi: [
                [0, 0, 0],       // 0 Black
                [205, 49, 49],   // 1 Red
                [13, 188, 121],  // 2 Green
                [229, 229, 16],  // 3 Yellow
                [36, 114, 200],  // 4 Blue
                [188, 63, 188],  // 5 Magenta
                [17, 168, 205],  // 6 Cyan
                [170, 170, 170], // 7 Gray (White)
                [102, 102, 102], // 8 DarkGray (Bright Black)
                [241, 76, 76],   // 9 LightRed
                [35, 209, 139],  // 10 LightGreen
                [245, 245, 67],  // 11 LightYellow
                [59, 142, 234],  // 12 LightBlue
                [214, 112, 214], // 13 LightMagenta
                [41, 184, 219],  // 14 LightCyan
                [255, 255, 255], // 15 White (Bright White)
            ],
        }
    }
}

impl TerminalPalette {
    pub fn resolve(&self, color: Color) -> [u8; 3] {
        match color {
            Color::Reset => self.fg,
            Color::Black => self.ansi[0],
            Color::Red => self.ansi[1],
            Color::Green => self.ansi[2],
            Color::Yellow => self.ansi[3],
            Color::Blue => self.ansi[4],
            Color::Magenta => self.ansi[5],
            Color::Cyan => self.ansi[6],
            Color::Gray => self.ansi[7],
            Color::DarkGray => self.ansi[8],
            Color::LightRed => self.ansi[9],
            Color::LightGreen => self.ansi[10],
            Color::LightYellow => self.ansi[11],
            Color::LightBlue => self.ansi[12],
            Color::LightMagenta => self.ansi[13],
            Color::LightCyan => self.ansi[14],
            Color::White => self.ansi[15],
            Color::Rgb(r, g, b) => [r, g, b],
            Color::Indexed(idx) => self.resolve_indexed(idx),
        }
    }

    fn resolve_indexed(&self, idx: u8) -> [u8; 3] {
        if idx < 16 {
            return self.ansi[idx as usize];
        }
        if idx < 232 {
            let n = idx - 16;
            let r = n / 36;
            let g = (n % 36) / 6;
            let b = n % 6;
            let to_u8 = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            return [to_u8(r), to_u8(g), to_u8(b)];
        }
        let gray = 8 + (idx - 232) * 10;
        [gray, gray, gray]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TmuxPaneOffset {
    pub left: u16,
    pub top: u16,
}

#[derive(Debug, Clone)]
pub struct KittyCapabilities {
    pub cell_size: CellSize,
    pub palette: TerminalPalette,
    pub in_tmux: bool,
    pub tmux_offset: TmuxPaneOffset,
}

impl KittyCapabilities {
    /// Probe the terminal (while in raw mode) for Kitty Graphics Protocol support,
    /// cell pixel dimensions (`CSI 16 t` / `TIOCGWINSZ`), and active OSC color palette.
    pub fn probe() -> Result<Self, String> {
        #[cfg(unix)]
        {
            probe_unix()
        }
        #[cfg(not(unix))]
        {
            Err("Kitty graphics probe is only supported on Unix".into())
        }
    }

    /// Re-query cell pixel dimensions (and tmux pane origin) after a terminal resize.
    pub fn refresh_cell_size(&mut self) {
        if let Some(size) = query_cell_size_from_winsize() {
            self.cell_size = size;
        }
        if self.in_tmux {
            self.tmux_offset = query_tmux_pane_offset();
        }
    }
}

fn query_cell_size_from_winsize() -> Option<CellSize> {
    let ws = crossterm::terminal::window_size().ok()?;
    if ws.columns > 0 && ws.rows > 0 && ws.width > 0 && ws.height > 0 {
        let w = (ws.width as u32) / (ws.columns as u32);
        let h = (ws.height as u32) / (ws.rows as u32);
        if w > 0 && h > 0 {
            return Some(CellSize {
                width: w,
                height: h,
            });
        }
    }
    None
}

fn is_in_tmux() -> bool {
    std::env::var_os("TMUX").is_some()
}

fn parse_tmux_pane_offset(output: &str) -> Option<TmuxPaneOffset> {
    let mut parts = output.split_whitespace();
    let left: u16 = parts.next()?.parse().ok()?;
    let pane_top: u16 = parts.next()?.parse().ok()?;
    let status = parts.next().unwrap_or("off");
    let status_pos = parts.next().unwrap_or("bottom");

    let status_rows: u16 = if status_pos == "top" {
        match status {
            "off" | "0" => 0,
            "on" => 1,
            other => other.parse().unwrap_or(1),
        }
    } else {
        0
    };

    Some(TmuxPaneOffset {
        left,
        top: pane_top.saturating_add(status_rows),
    })
}

fn query_tmux_pane_offset() -> TmuxPaneOffset {
    let mut cmd = std::process::Command::new("tmux");
    cmd.arg("display-message");
    if let Ok(pane) = std::env::var("TMUX_PANE") {
        if !pane.is_empty() {
            cmd.args(["-t", &pane]);
        }
    }
    cmd.args(["-p", "#{pane_left} #{pane_top} #{status} #{status-position}"]);

    cmd.output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| parse_tmux_pane_offset(&s))
        .unwrap_or_default()
}

fn wrap_tmux_passthrough(seq: &str) -> String {
    let mut out = String::with_capacity(seq.len() + 16);
    out.push_str("\x1bPtmux;");
    for ch in seq.chars() {
        if ch == '\x1b' {
            out.push('\x1b');
        }
        out.push(ch);
    }
    out.push_str("\x1b\\");
    out
}

fn write_kitty_seq<W: Write>(out: &mut W, seq: &str, in_tmux: bool) -> io::Result<()> {
    if in_tmux {
        out.write_all(wrap_tmux_passthrough(seq).as_bytes())
    } else {
        out.write_all(seq.as_bytes())
    }
}

#[cfg(unix)]
fn probe_unix() -> Result<KittyCapabilities, String> {
    use std::io::Read;
    use std::os::unix::io::AsRawFd;

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    const POLLIN: i16 = 0x0001;

    extern "C" {
        fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
    }

    let in_tmux = is_in_tmux();

    // Build batched probe: Kitty query + CSI 16 t + OSC 10 + OSC 4 (0..15) + DA1 sentinel
    let mut raw_query = String::with_capacity(512);
    raw_query.push_str("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
    raw_query.push_str("\x1b[16t");
    raw_query.push_str("\x1b]10;?\x07");
    for i in 0..16 {
        raw_query.push_str(&format!("\x1b]4;{};?\x07", i));
    }
    raw_query.push_str("\x1b[c");

    let wire_query = if in_tmux {
        wrap_tmux_passthrough(&raw_query)
    } else {
        raw_query
    };

    {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(wire_query.as_bytes())
            .map_err(|e| format!("failed to write probe: {e}"))?;
        stdout
            .flush()
            .map_err(|e| format!("failed to flush probe: {e}"))?;
    }

    let stdin = io::stdin();
    let fd = stdin.as_raw_fd();
    let deadline = Instant::now() + Duration::from_millis(120);
    let mut response = Vec::with_capacity(1024);
    let mut buf = [0u8; 512];

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining_ms = deadline.saturating_duration_since(now).as_millis() as i32;
        let mut pfd = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid stack-allocated `PollFd` with count 1.
        let ready = unsafe { poll(&mut pfd, 1, remaining_ms.min(20)) };
        if ready <= 0 {
            if !response.is_empty() && has_da1_response(&response) {
                break;
            }
            if ready < 0 {
                break;
            }
            continue;
        }

        let mut handle = stdin.lock();
        match handle.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                response.extend_from_slice(&buf[..n]);
                if has_da1_response(&response) {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    parse_probe_response(&response, in_tmux)
}

fn has_da1_response(bytes: &[u8]) -> bool {
    // DA1 response looks like `\x1b[?...c`
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == 0x1b && bytes[i + 1] == b'[' && bytes[i + 2] == b'?' {
            let mut j = i + 3;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'c' {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn parse_probe_response(bytes: &[u8], in_tmux: bool) -> Result<KittyCapabilities, String> {
    let text = String::from_utf8_lossy(bytes);

    // Check Kitty graphics OK response: `\x1b_Gi=31;OK`
    if !text.contains("_Gi=31;OK") {
        if in_tmux {
            return Err(
                "no Kitty OK response (running inside tmux; set `set -g allow-passthrough on` in tmux.conf)"
                    .into(),
            );
        }
        return Err("terminal did not reply with Kitty graphics OK".into());
    }

    let cell_size = parse_csi_16t(&text)
        .or_else(query_cell_size_from_winsize)
        .ok_or_else(|| "could not determine cell pixel size via CSI 16 t or TIOCGWINSZ".to_string())?;
    let palette = parse_osc_palette(&text);

    let tmux_offset = if in_tmux {
        query_tmux_pane_offset()
    } else {
        TmuxPaneOffset::default()
    };

    Ok(KittyCapabilities {
        cell_size,
        palette,
        in_tmux,
        tmux_offset,
    })
}

fn parse_csi_16t(text: &str) -> Option<CellSize> {
    // Response format: `\x1b[6;<height>;<width>t`
    let start = text.find("\x1b[6;")?;
    let rest = &text[start + 4..];
    let end = rest.find('t')?;
    let mut parts = rest[..end].split(';');
    let height: u32 = parts.next()?.parse().ok()?;
    let width: u32 = parts.next()?.parse().ok()?;
    if width > 0 && height > 0 {
        Some(CellSize { width, height })
    } else {
        None
    }
}

fn parse_osc_rgb(spec: &str) -> Option<[u8; 3]> {
    // Format: `rgb:RRRR/GGGG/BBBB` or `rgb:RR/GG/BB`
    let rgb = spec.strip_prefix("rgb:")?;
    let mut parts = rgb.split('/');
    let r = parse_osc_channel(parts.next()?)?;
    let g = parse_osc_channel(parts.next()?)?;
    let b = parse_osc_channel(parts.next()?)?;
    Some([r, g, b])
}

fn parse_osc_channel(hex: &str) -> Option<u8> {
    match hex.len() {
        2 => u8::from_str_radix(hex, 16).ok(),
        4 => u16::from_str_radix(hex, 16).ok().map(|v| (v >> 8) as u8),
        1 => u8::from_str_radix(hex, 16).ok().map(|v| v * 17),
        _ => None,
    }
}

fn parse_osc_palette(text: &str) -> TerminalPalette {
    let mut palette = TerminalPalette::default();
    let mut rest = text;

    while let Some(pos) = rest.find("\x1b]") {
        let after = &rest[pos + 2..];
        let end = after
            .find('\x07')
            .into_iter()
            .chain(after.find("\x1b\\"))
            .min();
        let Some(end_idx) = end else {
            break;
        };
        let body = &after[..end_idx];

        if let Some(rgb_spec) = body.strip_prefix("10;") {
            if let Some(rgb) = parse_osc_rgb(rgb_spec) {
                palette.fg = rgb;
            }
        } else if let Some(osc4) = body.strip_prefix("4;") {
            if let Some((idx_str, rgb_spec)) = osc4.split_once(';') {
                if let (Ok(idx), Some(rgb)) = (idx_str.parse::<usize>(), parse_osc_rgb(rgb_spec)) {
                    if idx < 16 {
                        palette.ansi[idx] = rgb;
                    }
                }
            }
        }

        rest = &after[end_idx + 1..];
    }

    palette
}

/// Parse `font-family` from a Ghostty config file (last non-comment entry wins).
pub fn parse_ghostty_font_family(contents: &str) -> Option<String> {
    let mut family: Option<String> = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            if key.trim() == "font-family" {
                let cleaned = val.trim().trim_matches('"').trim_matches('\'').trim();
                if cleaned.is_empty() {
                    family = None;
                } else {
                    family = Some(cleaned.to_string());
                }
            }
        }
    }
    family
}

fn detect_ghostty_font_family() -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(cfg_dir) = dirs::config_dir() {
        candidates.push(cfg_dir.join("ghostty").join("config"));
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".config").join("ghostty").join("config"));
        candidates.push(
            home.join("Library")
                .join("Application Support")
                .join("com.mitchellh.ghostty")
                .join("config"),
        );
    }

    for path in candidates {
        if let Ok(contents) = fs::read_to_string(&path) {
            if let Some(family) = parse_ghostty_font_family(&contents) {
                return Some(family);
            }
        }
    }
    None
}

struct FontSet {
    regular: Font,
    bold: Option<Font>,
}

impl FontSet {
    fn load(tape_font: Option<&str>) -> Option<Self> {
        // 1. Direct file path override in config
        if let Some(spec) = tape_font {
            let path = Path::new(spec);
            if path.is_file() {
                let bytes = fs::read(path).ok()?;
                let regular = Font::from_bytes(bytes, FontSettings::default()).ok()?;
                return Some(Self {
                    regular,
                    bold: None,
                });
            }
        }

        // 2. Resolve family name via fontdb (config override -> Ghostty config -> system monospace)
        let mut db = fontdb::Database::new();
        db.load_system_fonts();

        let requested_family = tape_font
            .map(ToOwned::to_owned)
            .or_else(detect_ghostty_font_family);

        let regular = requested_family
            .as_deref()
            .and_then(|name| {
                load_font_from_db(&db, &[fontdb::Family::Name(name)], fontdb::Weight::NORMAL)
            })
            .or_else(|| {
                load_font_from_db(&db, &[fontdb::Family::Monospace], fontdb::Weight::NORMAL)
            })
            .or_else(|| load_font_via_fc_match(requested_family.as_deref().unwrap_or("monospace")))?;

        let bold = requested_family
            .as_deref()
            .and_then(|name| {
                load_font_from_db(&db, &[fontdb::Family::Name(name)], fontdb::Weight::BOLD)
            })
            .or_else(|| {
                load_font_from_db(&db, &[fontdb::Family::Monospace], fontdb::Weight::BOLD)
            });

        Some(Self { regular, bold })
    }

    fn font_for(&self, modifiers: Modifier) -> &Font {
        if modifiers.contains(Modifier::BOLD) {
            self.bold.as_ref().unwrap_or(&self.regular)
        } else {
            &self.regular
        }
    }
}

fn load_font_via_fc_match(pattern: &str) -> Option<Font> {
    let output = std::process::Command::new("fc-match")
        .args(["--format=%{file}", pattern])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8(output.stdout).ok()?;
    let bytes = fs::read(path.trim()).ok()?;
    Font::from_bytes(bytes, FontSettings::default()).ok()
}

fn load_font_from_db(
    db: &fontdb::Database,
    families: &[fontdb::Family<'_>],
    weight: fontdb::Weight,
) -> Option<Font> {
    let id = db.query(&fontdb::Query {
        families,
        weight,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    })?;

    let mut loaded = None;
    db.with_face_data(id, |data, face_index| {
        let settings = FontSettings {
            collection_index: face_index,
            ..FontSettings::default()
        };
        loaded = Font::from_bytes(data, settings).ok();
    });
    loaded
}

#[derive(Debug, Clone, Copy)]
struct StripInfo {
    start_col: isize,
    width_px: u32,
    height_px: u32,
}

/// Renders the horizontal tape strip via the Kitty Graphics Protocol with pixel-level
/// source-rectangle cropping for smooth 60-120fps scrolling.
pub struct KittyTapeRenderer {
    caps: KittyCapabilities,
    fonts: FontSet,
    strip: Option<StripInfo>,
    active_image_id: Option<u32>,
    last_crop_x: Option<u32>,
    last_viewport: Option<Rect>,
}

impl KittyTapeRenderer {
    pub fn try_new(caps: KittyCapabilities, tape_font: Option<&str>) -> Option<Self> {
        let fonts = FontSet::load(tape_font)?;
        Some(Self {
            caps,
            fonts,
            strip: None,
            active_image_id: None,
            last_crop_x: None,
            last_viewport: None,
        })
    }

    pub fn cell_width(&self) -> u32 {
        self.caps.cell_size.width
    }

    /// Re-query terminal cell size and invalidate the cached strip (e.g. on resize).
    pub fn invalidate(&mut self) {
        self.caps.refresh_cell_size();
        self.strip = None;
        self.last_crop_x = None;
    }

    /// Delete any active Kitty graphics image from the terminal.
    pub fn clear<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        if let Some(id) = self.active_image_id.take() {
            let seq = format!("\x1b_Ga=d,d=i,i={},q=2\x1b\\", id);
            write_kitty_seq(out, &seq, self.caps.in_tmux)?;
            out.flush()?;
            self.strip = None;
            self.last_crop_x = None;
            self.last_viewport = None;
        }
        Ok(())
    }

    /// Rasterize and upload a fresh RGBA strip around `anchor_col`, then place it at `current_col`.
    pub fn update_content<W: Write>(
        &mut self,
        out: &mut W,
        spans: &[Span<'_>],
        viewport: Rect,
        anchor_col: f64,
        current_col: f64,
    ) -> io::Result<()> {
        if viewport.width == 0 || viewport.height == 0 {
            return self.clear(out);
        }

        let cell_w = self.caps.cell_size.width;
        let cell_h = self.caps.cell_size.height;
        let center_offset = (viewport.width as usize) / 2;

        // Center the strip so both `anchor_col` and `current_col` fit comfortably inside.
        let min_col = anchor_col.min(current_col).floor() as isize;
        let max_col = anchor_col.max(current_col).ceil() as isize;
        let strip_start_col = min_col - (center_offset as isize) - MARGIN_COLS;
        let extra_span = (max_col - min_col).max(0) as usize;
        let strip_cols = (viewport.width as usize) + extra_span + (2 * MARGIN_COLS as usize);
        let width_px = strip_cols as u32 * cell_w;
        let height_px = cell_h;

        let rgba = self.rasterize_strip(spans, strip_start_col, strip_cols, cell_w, cell_h);

        self.strip = Some(StripInfo {
            start_col: strip_start_col,
            width_px,
            height_px,
        });
        self.last_viewport = Some(viewport);
        self.last_crop_x = None;

        // Double-buffer image ID so the previous frame stays visible until the new one is placed
        let prev_id = self.active_image_id;
        let next_id = match prev_id {
            Some(KITTY_IMAGE_ID_A) => KITTY_IMAGE_ID_B,
            _ => KITTY_IMAGE_ID_A,
        };

        // Synchronized upload + atomic placement swap + delete previous image
        write_kitty_seq(out, "\x1b[?2026h", self.caps.in_tmux)?;
        write!(out, "\x1b[?25l")?;
        emit_kitty_upload(
            out,
            next_id,
            width_px,
            height_px,
            &rgba,
            self.caps.in_tmux,
        )?;

        let crop_x = compute_crop_x(
            current_col,
            center_offset,
            strip_start_col,
            cell_w,
            viewport.width as u32 * cell_w,
            width_px,
        );
        emit_kitty_place(
            out,
            next_id,
            KITTY_PLACEMENT_ID,
            viewport,
            crop_x,
            viewport.width as u32 * cell_w,
            height_px,
            self.caps.in_tmux,
            self.caps.tmux_offset,
        )?;
        if let Some(old_id) = prev_id {
            let del_seq = format!("\x1b_Ga=d,d=i,i={},q=2\x1b\\", old_id);
            write_kitty_seq(out, &del_seq, self.caps.in_tmux)?;
        }
        write_kitty_seq(out, "\x1b[?2026l", self.caps.in_tmux)?;
        out.flush()?;
        self.active_image_id = Some(next_id);
        self.last_crop_x = Some(crop_x);
        Ok(())
    }

    /// Lightweight per-frame placement update: sends only ~50 bytes (`a=p` with updated `x=crop_x`).
    /// Falls back to re-uploading the strip if `current_col` moved outside the cached margin.
    pub fn update_scroll<W: Write>(
        &mut self,
        out: &mut W,
        spans: &[Span<'_>],
        viewport: Rect,
        current_col: f64,
    ) -> io::Result<()> {
        if viewport.width == 0 || viewport.height == 0 {
            return self.clear(out);
        }

        let cell_w = self.caps.cell_size.width;
        let vp_w_px = viewport.width as u32 * cell_w;
        let center_offset = (viewport.width as usize) / 2;

        let needs_reupload = match (self.strip, self.last_viewport, self.active_image_id) {
            (Some(strip), Some(last_vp), Some(_)) if last_vp == viewport => {
                let raw_crop =
                    (current_col - center_offset as f64 - strip.start_col as f64) * cell_w as f64;
                raw_crop < 0.0 || raw_crop + (vp_w_px as f64) > (strip.width_px as f64)
            }
            _ => true,
        };

        if needs_reupload {
            return self.update_content(out, spans, viewport, current_col, current_col);
        }

        let strip = self.strip.unwrap();
        let active_id = self.active_image_id.unwrap();
        let crop_x = compute_crop_x(
            current_col,
            center_offset,
            strip.start_col,
            cell_w,
            vp_w_px,
            strip.width_px,
        );

        if self.last_crop_x == Some(crop_x) {
            return Ok(());
        }

        write_kitty_seq(out, "\x1b[?2026h", self.caps.in_tmux)?;
        emit_kitty_place(
            out,
            active_id,
            KITTY_PLACEMENT_ID,
            viewport,
            crop_x,
            vp_w_px,
            strip.height_px,
            self.caps.in_tmux,
            self.caps.tmux_offset,
        )?;
        write_kitty_seq(out, "\x1b[?2026l", self.caps.in_tmux)?;
        out.flush()?;
        self.last_crop_x = Some(crop_x);
        Ok(())
    }

    fn choose_px_size(&self, cell_w: u32, cell_h: u32) -> (f32, f32) {
        let mut px = (cell_h as f32) * 0.78;
        if let Some(lm) = self.fonts.regular.horizontal_line_metrics(1.0) {
            let line_h = (lm.ascent - lm.descent + lm.line_gap.max(0.0)).max(0.5);
            px = ((cell_h as f32) / line_h).clamp(cell_h as f32 * 0.65, cell_h as f32 * 0.92);
        }
        // Ensure glyph advance width does not exceed cell width
        let m_metrics = self.fonts.regular.metrics('M', px);
        if m_metrics.advance_width > (cell_w as f32) * 1.02 {
            px *= (cell_w as f32) / m_metrics.advance_width;
        }
        let baseline = self
            .fonts
            .regular
            .horizontal_line_metrics(px)
            .map(|lm| lm.ascent.round())
            .unwrap_or((cell_h as f32 * 0.78).round())
            .clamp(1.0, (cell_h.saturating_sub(1)) as f32);
        (px.max(6.0), baseline)
    }

    fn rasterize_strip(
        &self,
        spans: &[Span<'_>],
        strip_start_col: isize,
        strip_cols: usize,
        cell_w: u32,
        cell_h: u32,
    ) -> Vec<u8> {
        let width_px = strip_cols * (cell_w as usize);
        let height_px = cell_h as usize;
        let mut rgba = vec![0u8; width_px * height_px * 4];
        let (px_size, baseline) = self.choose_px_size(cell_w, cell_h);

        let mut tape_col: usize = 0;
        for span in spans {
            let style = span.style;
            let fg = self
                .caps
                .palette
                .resolve(style.fg.unwrap_or(Color::Reset));
            let bg = style
                .bg
                .filter(|c| *c != Color::Reset)
                .map(|c| self.caps.palette.resolve(c));
            let font = self.fonts.font_for(style.add_modifier);
            let underlined = style.add_modifier.contains(Modifier::UNDERLINED);
            let dim = style.add_modifier.contains(Modifier::DIM);

            for g in span.styled_graphemes(Style::default()) {
                let w = Span::raw(g.symbol).width();
                let rel_col = (tape_col as isize) - strip_start_col;

                if rel_col >= 0 && (rel_col as usize) + w <= strip_cols {
                    let cell_x = (rel_col as usize) * (cell_w as usize);
                    let cell_px_w = w * (cell_w as usize);

                    // Fill explicit background color if set
                    if let Some(bg_rgb) = bg {
                        for y in 0..height_px {
                            for x in cell_x..(cell_x + cell_px_w).min(width_px) {
                                let idx = (y * width_px + x) * 4;
                                rgba[idx] = bg_rgb[0];
                                rgba[idx + 1] = bg_rgb[1];
                                rgba[idx + 2] = bg_rgb[2];
                                rgba[idx + 3] = 255;
                            }
                        }
                    }

                    // Rasterize first scalar value of grapheme
                    if let Some(ch) = g.symbol.chars().next() {
                        if ch != ' ' {
                            let (metrics, bitmap) = font.rasterize(ch, px_size);
                            let x_pad = ((cell_px_w as f32 - metrics.advance_width) * 0.5).max(0.0);
                            let glyph_x0 = (cell_x as isize) + (x_pad.round() as isize) + (metrics.xmin as isize);
                            let glyph_y0 = (baseline as isize) - (metrics.height as isize) - (metrics.ymin as isize);

                            for gy in 0..metrics.height {
                                let dst_y = glyph_y0 + (gy as isize);
                                if dst_y < 0 || dst_y >= (height_px as isize) {
                                    continue;
                                }
                                for gx in 0..metrics.width {
                                    let dst_x = glyph_x0 + (gx as isize);
                                    if dst_x < 0 || dst_x >= (width_px as isize) {
                                        continue;
                                    }
                                    let mut cov = bitmap[gy * metrics.width + gx];
                                    if cov == 0 {
                                        continue;
                                    }
                                    if dim {
                                        cov = ((cov as u16 * 150) / 255) as u8;
                                    }
                                    let idx = (dst_y as usize * width_px + dst_x as usize) * 4;
                                    blend_pixel(&mut rgba[idx..idx + 4], fg, cov);
                                }
                            }
                        }
                    }

                    // Draw underline if styled (e.g. Status::Cursor)
                    if underlined && height_px >= 2 {
                        let thickness = (height_px / 14).clamp(1, 2);
                        let y_start = height_px.saturating_sub(thickness + 1);
                        for y in y_start..(y_start + thickness).min(height_px) {
                            for x in cell_x..(cell_x + cell_px_w).min(width_px) {
                                let idx = (y * width_px + x) * 4;
                                blend_pixel(&mut rgba[idx..idx + 4], fg, 230);
                            }
                        }
                    }
                }

                tape_col += w;
            }
        }

        rgba
    }
}

fn blend_pixel(dst: &mut [u8], fg: [u8; 3], alpha: u8) {
    if dst[3] == 0 {
        dst[0] = fg[0];
        dst[1] = fg[1];
        dst[2] = fg[2];
        dst[3] = alpha;
    } else {
        let a = alpha as u16;
        let inv = 255 - a;
        dst[0] = ((fg[0] as u16 * a + dst[0] as u16 * inv) / 255) as u8;
        dst[1] = ((fg[1] as u16 * a + dst[1] as u16 * inv) / 255) as u8;
        dst[2] = ((fg[2] as u16 * a + dst[2] as u16 * inv) / 255) as u8;
        dst[3] = dst[3].saturating_add(alpha);
    }
}

pub fn compute_crop_x(
    current_col: f64,
    center_offset: usize,
    strip_start_col: isize,
    cell_w: u32,
    vp_w_px: u32,
    strip_w_px: u32,
) -> u32 {
    let raw = ((current_col - center_offset as f64 - strip_start_col as f64) * cell_w as f64)
        .round() as i64;
    let max_x = strip_w_px.saturating_sub(vp_w_px) as i64;
    raw.clamp(0, max_x) as u32
}

fn emit_kitty_upload<W: Write>(
    out: &mut W,
    image_id: u32,
    width_px: u32,
    height_px: u32,
    rgba: &[u8],
    in_tmux: bool,
) -> io::Result<()> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(rgba)?;
    let compressed = encoder.finish()?;

    let encoded = BASE64.encode(&compressed);
    let bytes = encoded.as_bytes();

    if bytes.is_empty() {
        return Ok(());
    }

    let mut offset = 0;
    let mut first = true;
    while offset < bytes.len() {
        let end = (offset + KITTY_CHUNK_SIZE).min(bytes.len());
        let more = if end < bytes.len() { 1 } else { 0 };
        let chunk = std::str::from_utf8(&bytes[offset..end]).unwrap_or_default();

        let seq = if first {
            first = false;
            format!(
                "\x1b_Ga=t,f=32,o=z,s={},v={},i={},q=2,m={};{}\x1b\\",
                width_px, height_px, image_id, more, chunk
            )
        } else {
            format!("\x1b_Gm={},q=2;{}\x1b\\", more, chunk)
        };
        write_kitty_seq(out, &seq, in_tmux)?;
        offset = end;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_kitty_place<W: Write>(
    out: &mut W,
    image_id: u32,
    placement_id: u32,
    viewport: Rect,
    crop_x: u32,
    vp_w_px: u32,
    height_px: u32,
    in_tmux: bool,
    tmux_offset: TmuxPaneOffset,
) -> io::Result<()> {
    // Save outer cursor, move to exact outer-terminal coordinates, place without advancing
    // cursor (C=1), then restore outer cursor. When inside tmux, include the cursor move
    // inside the DCS passthrough using the pane's absolute origin because tmux buffers
    // pane-level cursor moves lazily and does not flush them before passthrough.
    let row = if in_tmux {
        tmux_offset.top + viewport.y + 1
    } else {
        viewport.y + 1
    };
    let col = if in_tmux {
        tmux_offset.left + viewport.x + 1
    } else {
        viewport.x + 1
    };
    let seq = format!(
        "\x1b7\x1b[{};{}H\x1b_Ga=p,i={},p={},x={},y=0,w={},h={},c={},r=1,C=1,q=2\x1b\\\x1b8",
        row, col, image_id, placement_id, crop_x, vp_w_px, height_px, viewport.width
    );
    write_kitty_seq(out, &seq, in_tmux)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ghostty_font_family() {
        let cfg = r#"
            # comment
            font-family = "JetBrains Mono"
            theme = catppuccin-mocha
        "#;
        assert_eq!(
            parse_ghostty_font_family(cfg).as_deref(),
            Some("JetBrains Mono")
        );

        let overridden = r#"
            font-family = Fira Code
            font-family =
            font-family = 'Iosevka Term'
        "#;
        assert_eq!(
            parse_ghostty_font_family(overridden).as_deref(),
            Some("Iosevka Term")
        );

        let cleared = r#"
            font-family = Fira Code
            font-family =
        "#;
        assert_eq!(parse_ghostty_font_family(cleared), None);
    }

    #[test]
    fn parses_csi_16t_cell_size() {
        let resp = "\x1b_Gi=31;OK\x1b\\\x1b[6;22;11t\x1b[?62;22c";
        assert_eq!(
            parse_csi_16t(resp),
            Some(CellSize {
                width: 11,
                height: 22
            })
        );
        assert!(has_da1_response(resp.as_bytes()));
    }

    #[test]
    fn parses_osc_palette_colors() {
        let resp = "\x1b]10;rgb:eeee/dddd/cccc\x07\x1b]4;2;rgb:1111/aaaa/5555\x1b\\\x1b[?62c";
        let pal = parse_osc_palette(resp);
        assert_eq!(pal.fg, [0xee, 0xdd, 0xcc]);
        assert_eq!(pal.resolve(Color::Green), [0x11, 0xaa, 0x55]);
        assert_eq!(pal.resolve(Color::Rgb(1, 2, 3)), [1, 2, 3]);
    }

    #[test]
    fn computes_pixel_crop_x_accurately() {
        // viewport 40 cols (center=20), strip starts at -44, cell_w=10, strip_cols=88 (880px)
        let crop0 = compute_crop_x(0.0, 20, -44, 10, 400, 880);
        assert_eq!(crop0, 240); // (0 - 20 - (-44)) * 10 = 240

        let crop_half = compute_crop_x(0.5, 20, -44, 10, 400, 880);
        assert_eq!(crop_half, 245); // shifted right by 5px (half a cell)

        let crop1 = compute_crop_x(1.0, 20, -44, 10, 400, 880);
        assert_eq!(crop1, 250);
    }

    #[test]
    fn emits_valid_kitty_placement_and_chunked_upload() {
        let mut out = Vec::new();
        let vp = Rect::new(2, 5, 40, 1);
        emit_kitty_place(
            &mut out,
            42,
            1,
            vp,
            245,
            400,
            20,
            false,
            TmuxPaneOffset::default(),
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert_eq!(
            s,
            "\x1b7\x1b[6;3H\x1b_Ga=p,i=42,p=1,x=245,y=0,w=400,h=20,c=40,r=1,C=1,q=2\x1b\\\x1b8"
        );

        // In tmux, cursor save/move/restore are wrapped inside DCS passthrough with pane origin
        let mut tmux_out = Vec::new();
        let offset = TmuxPaneOffset { left: 10, top: 1 };
        emit_kitty_place(&mut tmux_out, 42, 1, vp, 245, 400, 20, true, offset).unwrap();
        let ts = String::from_utf8(tmux_out).unwrap();
        assert_eq!(
            ts,
            "\x1bPtmux;\x1b\x1b7\x1b\x1b[7;13H\x1b\x1b_Ga=p,i=42,p=1,x=245,y=0,w=400,h=20,c=40,r=1,C=1,q=2\x1b\x1b\\\x1b\x1b8\x1b\\"
        );

        assert_eq!(
            parse_tmux_pane_offset("0 0 on top"),
            Some(TmuxPaneOffset { left: 0, top: 1 })
        );
        assert_eq!(
            parse_tmux_pane_offset("80 2 on bottom"),
            Some(TmuxPaneOffset { left: 80, top: 2 })
        );
        assert_eq!(
            parse_tmux_pane_offset("0 0 2 top"),
            Some(TmuxPaneOffset { left: 0, top: 2 })
        );

        // Large payload compresses with zlib (o=z) and chunks cleanly
        let mut upload = Vec::new();
        let rgba: Vec<u8> = (0..12000).map(|i| ((i * 73 + 17) % 251) as u8).collect();
        emit_kitty_upload(&mut upload, 42, 60, 50, &rgba, false).unwrap();
        let us = String::from_utf8(upload).unwrap();
        assert!(us.starts_with("\x1b_Ga=t,f=32,o=z,s=60,v=50,i=42,q=2,m="));
        assert!(us.contains("m=0;"));
    }
}
