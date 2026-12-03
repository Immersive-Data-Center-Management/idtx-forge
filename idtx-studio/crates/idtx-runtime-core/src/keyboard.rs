//! Physical keyboard input shared by the windowed player and headless checks.
use idtx_studio_session::StudioSession;
use winit::event::ElementState;
use winit::keyboard::{KeyCode, PhysicalKey};

/// Feed a window's physical key press/release into the active session's router.
/// Host shortcuts (such as desktop Escape) are handled before this adapter.
/// Repeated presses remain held; the router derives action edges once per frame.
pub fn forward_input(session: &mut StudioSession, key: PhysicalKey, state: ElementState) {
    let PhysicalKey::Code(code) = key else { return; };
    let Some(source) = keycode_to_source(code) else { return; };
    match state {
        ElementState::Pressed => session.press_input(source),
        ElementState::Released => session.release_input(source),
    }
}

/// Layout-independent `Device/Control` names used by `input_map.toml`.
/// Forward the keyboard independently of any demo's bindings. The input router
/// decides which keys have actions; dropping non-WASD keys here makes an authored
/// binding work in direct-input tests but silently fail in a packaged player.
pub(crate) fn keycode_to_source(code: KeyCode) -> Option<&'static str> {
    Some(match code {
        KeyCode::KeyA => "Key/A",
        KeyCode::KeyB => "Key/B",
        KeyCode::KeyC => "Key/C",
        KeyCode::KeyD => "Key/D",
        KeyCode::KeyE => "Key/E",
        KeyCode::KeyF => "Key/F",
        KeyCode::KeyG => "Key/G",
        KeyCode::KeyH => "Key/H",
        KeyCode::KeyI => "Key/I",
        KeyCode::KeyJ => "Key/J",
        KeyCode::KeyK => "Key/K",
        KeyCode::KeyL => "Key/L",
        KeyCode::KeyM => "Key/M",
        KeyCode::KeyN => "Key/N",
        KeyCode::KeyO => "Key/O",
        KeyCode::KeyP => "Key/P",
        KeyCode::KeyQ => "Key/Q",
        KeyCode::KeyR => "Key/R",
        KeyCode::KeyS => "Key/S",
        KeyCode::KeyT => "Key/T",
        KeyCode::KeyU => "Key/U",
        KeyCode::KeyV => "Key/V",
        KeyCode::KeyW => "Key/W",
        KeyCode::KeyX => "Key/X",
        KeyCode::KeyY => "Key/Y",
        KeyCode::KeyZ => "Key/Z",
        KeyCode::Digit0 => "Key/0",
        KeyCode::Digit1 => "Key/1",
        KeyCode::Digit2 => "Key/2",
        KeyCode::Digit3 => "Key/3",
        KeyCode::Digit4 => "Key/4",
        KeyCode::Digit5 => "Key/5",
        KeyCode::Digit6 => "Key/6",
        KeyCode::Digit7 => "Key/7",
        KeyCode::Digit8 => "Key/8",
        KeyCode::Digit9 => "Key/9",
        KeyCode::Space => "Key/Space",
        KeyCode::Tab => "Key/Tab",
        KeyCode::Enter => "Key/Enter",
        KeyCode::Escape => "Key/Escape",
        KeyCode::Backspace => "Key/Backspace",
        KeyCode::Delete => "Key/Delete",
        KeyCode::Insert => "Key/Insert",
        KeyCode::Home => "Key/Home",
        KeyCode::End => "Key/End",
        KeyCode::PageUp => "Key/PageUp",
        KeyCode::PageDown => "Key/PageDown",
        KeyCode::ArrowUp => "Key/ArrowUp",
        KeyCode::ArrowDown => "Key/ArrowDown",
        KeyCode::ArrowLeft => "Key/ArrowLeft",
        KeyCode::ArrowRight => "Key/ArrowRight",
        KeyCode::Backquote => "Key/Backquote",
        KeyCode::Minus => "Key/Minus",
        KeyCode::Equal => "Key/Equal",
        KeyCode::BracketLeft => "Key/BracketLeft",
        KeyCode::BracketRight => "Key/BracketRight",
        KeyCode::Backslash => "Key/Backslash",
        KeyCode::Semicolon => "Key/Semicolon",
        KeyCode::Quote => "Key/Quote",
        KeyCode::Comma => "Key/Comma",
        KeyCode::Period => "Key/Period",
        KeyCode::Slash => "Key/Slash",
        KeyCode::ShiftLeft | KeyCode::ShiftRight => "Key/Shift",
        KeyCode::ControlLeft | KeyCode::ControlRight => "Key/Control",
        KeyCode::AltLeft | KeyCode::AltRight => "Key/Alt",
        KeyCode::SuperLeft | KeyCode::SuperRight => "Key/Super",
        KeyCode::F1 => "Key/F1",
        KeyCode::F2 => "Key/F2",
        KeyCode::F3 => "Key/F3",
        KeyCode::F4 => "Key/F4",
        KeyCode::F5 => "Key/F5",
        KeyCode::F6 => "Key/F6",
        KeyCode::F7 => "Key/F7",
        KeyCode::F8 => "Key/F8",
        KeyCode::F9 => "Key/F9",
        KeyCode::F10 => "Key/F10",
        KeyCode::F11 => "Key/F11",
        KeyCode::F12 => "Key/F12",
        _ => return None,
    })
}
