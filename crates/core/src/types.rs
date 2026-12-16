// Shared vocabulary of the whole project: geometry, UI elements, snapshots, input events.
// Invariant: every coordinate is in "desktop units", the unit the OS input API uses
// (points on macOS, physical pixels on Windows), origin at the top-left of the main display.

use serde::{Deserialize, Serialize};

/// A position in desktop units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// A rectangle in desktop units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn center(&self) -> Point {
        Point::new(self.x + self.w / 2, self.y + self.h / 2)
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            self.w as i64 * self.h as i64
        }
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.x + self.w && p.y < self.y + self.h
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        !self.is_empty()
            && !o.is_empty()
            && self.x < o.x + o.w
            && o.x < self.x + self.w
            && self.y < o.y + o.h
            && o.y < self.y + self.h
    }
    /// Smallest rectangle covering both.
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        let r = (self.x + self.w).max(o.x + o.w);
        let b = (self.y + self.h).max(o.y + o.h);
        Rect::new(x, y, r - x, b - y)
    }
}

/// Identifier of a UI element. A backend gives the same underlying element the same id for as
/// long as it exists, so ids can be diffed between snapshots and referenced by the model.
pub type ElementId = u32;

/// What kind of control an element is. Kept small on purpose: the model sees the short code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    Button,
    Link,
    TextField,
    TextArea,
    CheckBox,
    Radio,
    Menu,
    MenuItem,
    MenuBarItem,
    Tab,
    ComboBox,
    Slider,
    List,
    Row,
    Cell,
    Image,
    Text,
    Heading,
    Window,
    Dialog,
    Toolbar,
    Group,
    ScrollArea,
    WebArea,
    Other,
}

impl Role {
    pub const ALL: [Role; 25] = [
        Role::Button,
        Role::Link,
        Role::TextField,
        Role::TextArea,
        Role::CheckBox,
        Role::Radio,
        Role::Menu,
        Role::MenuItem,
        Role::MenuBarItem,
        Role::Tab,
        Role::ComboBox,
        Role::Slider,
        Role::List,
        Role::Row,
        Role::Cell,
        Role::Image,
        Role::Text,
        Role::Heading,
        Role::Window,
        Role::Dialog,
        Role::Toolbar,
        Role::Group,
        Role::ScrollArea,
        Role::WebArea,
        Role::Other,
    ];

    /// The short code used in the screen text sent to the model.
    pub fn code(self) -> &'static str {
        match self {
            Role::Button => "btn",
            Role::Link => "link",
            Role::TextField => "field",
            Role::TextArea => "area",
            Role::CheckBox => "check",
            Role::Radio => "radio",
            Role::Menu => "menu",
            Role::MenuItem => "item",
            Role::MenuBarItem => "mbar",
            Role::Tab => "tab",
            Role::ComboBox => "combo",
            Role::Slider => "slider",
            Role::List => "list",
            Role::Row => "row",
            Role::Cell => "cell",
            Role::Image => "img",
            Role::Text => "text",
            Role::Heading => "head",
            Role::Window => "win",
            Role::Dialog => "dialog",
            Role::Toolbar => "tool",
            Role::Group => "group",
            Role::ScrollArea => "scroll",
            Role::WebArea => "web",
            Role::Other => "el",
        }
    }

    pub fn from_code(code: &str) -> Option<Role> {
        Role::ALL.iter().copied().find(|r| r.code() == code)
    }

    /// True for controls a user acts on (as opposed to containers and static text).
    pub fn interactive(self) -> bool {
        matches!(
            self,
            Role::Button
                | Role::Link
                | Role::TextField
                | Role::TextArea
                | Role::CheckBox
                | Role::Radio
                | Role::MenuItem
                | Role::MenuBarItem
                | Role::Tab
                | Role::ComboBox
                | Role::Slider
                | Role::Row
                | Role::Cell
        )
    }

    pub fn editable(self) -> bool {
        matches!(self, Role::TextField | Role::TextArea | Role::ComboBox)
    }
}

/// State bits of an element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Flags(pub u16);

impl Flags {
    pub const DISABLED: u16 = 1;
    pub const FOCUSED: u16 = 1 << 1;
    pub const SELECTED: u16 = 1 << 2;
    pub const CHECKED: u16 = 1 << 3;
    pub const EXPANDED: u16 = 1 << 4;
    /// A password or other secure field. Backends must never read its value.
    pub const SECURE: u16 = 1 << 5;
    pub const EDITABLE: u16 = 1 << 6;

    pub fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }
    pub fn with(mut self, bit: u16) -> Self {
        self.0 |= bit;
        self
    }
    pub fn set(&mut self, bit: u16, on: bool) {
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }
}

/// One UI element as read from the accessibility tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element {
    pub id: ElementId,
    pub role: Role,
    /// Human-readable name: title, description or, for static text, the text itself.
    pub label: String,
    /// Current value for fields, sliders and the like. Always `None` for secure fields.
    pub value: Option<String>,
    pub rect: Rect,
    pub flags: Flags,
    /// Nesting depth below the window, for reading order and context.
    pub depth: u8,
}

impl Element {
    pub fn enabled(&self) -> bool {
        !self.flags.has(Flags::DISABLED)
    }
}

/// The accessibility view of what is on screen right now.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    /// Increases by one per snapshot taken by a backend.
    pub seq: u64,
    /// When the snapshot was taken, `clock::now_ms()`.
    pub ts_ms: u64,
    /// Name of the frontmost application.
    pub app: String,
    /// Title of its focused window.
    pub window: String,
    pub window_rect: Rect,
    /// Bounds of the display the window is on.
    pub screen: Rect,
    /// Pixels per desktop unit on that display.
    pub scale: f32,
    pub cursor: Point,
    pub focused: Option<ElementId>,
    /// Elements in reading order (top to bottom, then left to right).
    pub elements: Vec<Element>,
    /// True when the element budget or the deadline cut the tree short.
    pub truncated: bool,
    /// How long the backend took to build it, in microseconds.
    pub took_us: u32,
}

impl Snapshot {
    pub fn get(&self, id: ElementId) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }
}

/// Limits for building a snapshot.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotOpts {
    /// Stop after this many elements.
    pub max_elements: usize,
    /// Stop after this much time.
    pub deadline_ms: u32,
    /// Include static text and headings, not only controls.
    pub include_text: bool,
    /// Include the app's menu bar items (top level only; open menus are always included).
    pub include_menu_bar: bool,
}

impl Default for SnapshotOpts {
    fn default() -> Self {
        Self {
            max_elements: 350,
            deadline_ms: 80,
            include_text: true,
            include_menu_bar: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Modifier keys held during a click or key press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Mods(pub u8);

impl Mods {
    /// Command on macOS, the Windows key on Windows.
    pub const META: u8 = 1;
    pub const CTRL: u8 = 1 << 1;
    /// Option on macOS.
    pub const ALT: u8 = 1 << 2;
    pub const SHIFT: u8 = 1 << 3;

    pub const NONE: Mods = Mods(0);

    pub fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }
    pub fn with(mut self, bit: u8) -> Self {
        self.0 |= bit;
        self
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// A key on the keyboard, independent of layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Key {
    /// A printable character, lower case for letters.
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// Function key F1 to F24.
    F(u8),
}

/// A synthetic input event a backend injects. Each variant is one complete gesture, so a backend
/// can post it as a single batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Input {
    /// Move the pointer without pressing anything.
    Move { to: Point },
    /// Press and release `button` `count` times at `at` (1 = click, 2 = double click).
    Click {
        at: Point,
        button: MouseButton,
        count: u8,
        mods: Mods,
    },
    /// Press at `from`, move to `to`, release.
    Drag { from: Point, to: Point },
    /// Scroll by whole lines at `at`. Positive `dy` scrolls the content down (towards the end).
    Scroll { at: Point, dx: i32, dy: i32 },
    /// Press and release `key` with `mods` held.
    KeyPress { key: Key, mods: Mods },
    /// Type text as Unicode, independent of the keyboard layout.
    Text { text: String },
}

/// Real (not injected) user input, as seen by a backend's input watch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserEventKind {
    MouseMove,
    MouseDown,
    Scroll,
    KeyDown { escape: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserEvent {
    pub kind: UserEventKind,
    pub ts_ms: u64,
}

/// Something on screen changed (from the capture stream or accessibility notifications).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenChange {
    pub ts_ms: u64,
    /// The changed area when the backend knows it.
    pub dirty: Option<Rect>,
}

/// One display.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub id: u32,
    pub bounds: Rect,
    pub scale: f32,
    pub refresh_hz: f32,
    pub main: bool,
}

/// Options for a one-shot screenshot.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShotOpts {
    /// Area to capture in desktop units. `None` = the display the frontmost window is on.
    pub region: Option<Rect>,
    /// Scale the image down so that neither side exceeds this many pixels. One image pixel per
    /// desktop unit is preferred when it fits.
    pub max_side: u32,
    /// JPEG quality 1 to 100.
    pub quality: u8,
}

impl Default for ShotOpts {
    fn default() -> Self {
        Self {
            region: None,
            max_side: 1568,
            quality: 70,
        }
    }
}

/// A screenshot, already encoded.
#[derive(Clone, Debug)]
pub struct Shot {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The area of the desktop the image covers.
    pub region: Rect,
}

impl Shot {
    /// Map an image pixel back to desktop units.
    pub fn to_desktop(&self, px: i32, py: i32) -> Point {
        let w = self.width.max(1) as i64;
        let h = self.height.max(1) as i64;
        Point::new(
            self.region.x + (px as i64 * self.region.w as i64 / w) as i32,
            self.region.y + (py as i64 * self.region.h as i64 / h) as i32,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Os {
    MacOs,
    Windows,
    Fake,
}

impl Os {
    pub fn code(self) -> &'static str {
        match self {
            Os::MacOs => "macos",
            Os::Windows => "windows",
            Os::Fake => "fake",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PermissionKind {
    /// Reading the accessibility tree and posting input.
    Accessibility,
    ScreenCapture,
    Microphone,
}

/// Which permissions the OS has granted this process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    pub accessibility: bool,
    pub screen_capture: bool,
    pub microphone: bool,
}
