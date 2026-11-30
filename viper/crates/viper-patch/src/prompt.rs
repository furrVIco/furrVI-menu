//! The update prompt: "A VIper update is available" with **Update VIper** and **Skip**, and a
//! "Don't ask me again for 7 days" checkbox.
//!
//! On Windows it is a task dialog (comctl32 6, which the program's manifest selects). It is looked
//! up when needed rather than imported, so a system without it falls back to a message box with
//! Yes/No and a second one for the 7 days instead of failing to start. Elsewhere it asks on the
//! terminal.

use crate::update::{Decision, Offer, SNOOZE_DAYS};

fn texts(o: &Offer) -> (String, String) {
    let mut body = format!("VIper {} is installed. Version {} is available.", o.current, o.version);
    if !o.notes.is_empty() {
        body.push_str("\n\n");
        body.push_str(&o.notes);
    }
    body.push_str("\n\nUpdates are signed by the VIper release key and checked before anything is replaced. Your settings are kept.");
    ("A VIper update is available".into(), body)
}

/// Asks the player whether to install `o`.
pub fn ask(o: &Offer) -> Decision {
    let (title, body) = texts(o);
    imp::ask(&title, &body)
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use super::{Decision, SNOOZE_DAYS};

    const ID_UPDATE: i32 = 100;
    const ID_SKIP: i32 = 101;
    const TDF_ALLOW_DIALOG_CANCELLATION: u32 = 0x0008;
    const TDF_POSITION_RELATIVE_TO_WINDOW: u32 = 0x1000;
    /// `MAKEINTRESOURCEW(-3)`: the information icon.
    const TD_INFORMATION_ICON: usize = 0xFFFD;
    const MB_YESNO: u32 = 0x4;
    const MB_ICONQUESTION: u32 = 0x20;
    const MB_DEFBUTTON2: u32 = 0x100;
    const IDYES: i32 = 6;

    /// `TASKDIALOG_BUTTON` (commctrl.h declares the task dialog structures with 1-byte packing).
    #[repr(C, packed)]
    struct Button {
        id: i32,
        text: *const u16,
    }

    /// `TASKDIALOGCONFIG`, 1-byte packed.
    #[repr(C, packed)]
    struct Config {
        size: u32,
        parent: *mut c_void,
        instance: *mut c_void,
        flags: u32,
        common_buttons: u32,
        window_title: *const u16,
        main_icon: usize,
        main_instruction: *const u16,
        content: *const u16,
        button_count: u32,
        buttons: *const Button,
        default_button: i32,
        radio_count: u32,
        radios: *const Button,
        default_radio: i32,
        verification_text: *const u16,
        expanded_info: *const u16,
        expanded_control_text: *const u16,
        collapsed_control_text: *const u16,
        footer_icon: usize,
        footer: *const u16,
        callback: *const c_void,
        callback_data: isize,
        width: u32,
    }

    const _: () = assert!(core::mem::size_of::<Config>() == 160);
    const _: () = assert!(core::mem::size_of::<Button>() == 12);

    type TaskDialogIndirect = unsafe extern "system" fn(*const Config, *mut i32, *mut i32, *mut i32) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(owner: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn task_dialog() -> Option<TaskDialogIndirect> {
        let lib = wide("comctl32.dll");
        // SAFETY: plain Win32 calls; the pointer is only used with the documented signature.
        unsafe {
            let m = LoadLibraryW(lib.as_ptr());
            if m.is_null() {
                return None;
            }
            let f = GetProcAddress(m, c"TaskDialogIndirect".as_ptr().cast());
            (!f.is_null()).then(|| std::mem::transmute::<*const c_void, TaskDialogIndirect>(f))
        }
    }

    pub fn ask(title: &str, body: &str) -> Decision {
        let caption = wide("VIper");
        let (title_w, body_w) = (wide(title), wide(body));
        let parent = crate::owner::hwnd();
        if let Some(td) = task_dialog() {
            let (update, skip) = (wide("Update VIper"), wide("Skip"));
            let check = wide(&format!("Don't ask me again for {SNOOZE_DAYS} days"));
            let buttons = [
                Button {
                    id: ID_UPDATE,
                    text: update.as_ptr(),
                },
                Button {
                    id: ID_SKIP,
                    text: skip.as_ptr(),
                },
            ];
            let cfg = Config {
                size: core::mem::size_of::<Config>() as u32,
                parent,
                instance: null_mut(),
                flags: TDF_ALLOW_DIALOG_CANCELLATION | if parent.is_null() { 0 } else { TDF_POSITION_RELATIVE_TO_WINDOW },
                common_buttons: 0,
                window_title: caption.as_ptr(),
                main_icon: TD_INFORMATION_ICON,
                main_instruction: title_w.as_ptr(),
                content: body_w.as_ptr(),
                button_count: buttons.len() as u32,
                buttons: buttons.as_ptr(),
                default_button: ID_UPDATE,
                radio_count: 0,
                radios: null(),
                default_radio: 0,
                verification_text: check.as_ptr(),
                expanded_info: null(),
                expanded_control_text: null(),
                collapsed_control_text: null(),
                footer_icon: 0,
                footer: null(),
                callback: null(),
                callback_data: 0,
                width: 0,
            };
            let (mut pressed, mut radio, mut checked) = (0i32, 0i32, 0i32);
            // SAFETY: `cfg` and everything it points to outlive the call.
            let hr = unsafe { td(&cfg, &mut pressed, &mut radio, &mut checked) };
            if hr >= 0 {
                return match (pressed, checked != 0) {
                    (ID_UPDATE, _) => Decision::Update,
                    (_, true) => Decision::SkipForDays(SNOOZE_DAYS),
                    _ => Decision::Skip, // Skip, Esc or the close button
                };
            }
        }
        // No task dialog: two message boxes.
        let text = wide(&format!("{title}\n\n{body}\n\nUpdate VIper now?"));
        if unsafe { MessageBoxW(parent, text.as_ptr(), caption.as_ptr(), MB_YESNO | MB_ICONQUESTION) } == IDYES {
            return Decision::Update;
        }
        let again = wide(&format!("Don't ask me again for {SNOOZE_DAYS} days?"));
        if unsafe { MessageBoxW(parent, again.as_ptr(), caption.as_ptr(), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) } == IDYES {
            Decision::SkipForDays(SNOOZE_DAYS)
        } else {
            Decision::Skip
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::io::{BufRead, Write};

    use super::{Decision, SNOOZE_DAYS};

    pub fn ask(title: &str, body: &str) -> Decision {
        print!("{title}\n{body}\n\n[U]pdate VIper, [S]kip, or skip and don't ask for {SNOOZE_DAYS} [d]ays? ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        match line.trim().to_ascii_lowercase().as_str() {
            "" | "u" | "update" => Decision::Update,
            "d" | "days" => Decision::SkipForDays(SNOOZE_DAYS),
            _ => Decision::Skip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_says_what_and_why() {
        let (t, b) = texts(&Offer {
            current: "0.1.0".into(),
            version: "0.2.0".into(),
            notes: "Faster patching.".into(),
        });
        assert_eq!(t, "A VIper update is available");
        assert!(b.contains("0.1.0") && b.contains("0.2.0") && b.contains("Faster patching."));
    }
}
