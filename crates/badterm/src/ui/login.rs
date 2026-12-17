//! The SSH login dialog: asks for a password, a key passphrase, or a
//! keyboard-interactive question while connecting.

use badterm_core::screen::Screen;
use badterm_core::session::{AuthPrompt, PromptKind};

use super::*;

const W: usize = 64;

pub struct LoginPrompt {
    pub title: String,
    pub instructions: String,
    pub question: String,
    /// Whether the answer is shown as typed.
    pub echo: bool,
    pub field: TextField,
    /// Whether "remember" is offered: passwords for directory entries only.
    pub can_remember: bool,
    pub remember: bool,
    /// Where a remembered password goes, for the label.
    pub keychain: bool,
    /// A RIPscrip text variable's question, not a login.
    pub rip: bool,
}

pub enum LoginAction {
    None,
    Answer(String),
    Cancel,
}

impl LoginPrompt {
    pub fn new(prompt: &AuthPrompt, in_directory: bool, keychain: bool) -> LoginPrompt {
        LoginPrompt {
            title: prompt.title.clone(),
            instructions: prompt.instructions.clone(),
            question: prompt.prompt.clone(),
            echo: prompt.echo,
            field: TextField::new("", 500),
            can_remember: in_directory && prompt.kind == PromptKind::Password,
            remember: false,
            keychain,
            rip: false,
        }
    }

    /// RIPscrip asking for a text variable (see [`badterm_core::rip::Question`]).
    pub fn rip_question(q: &badterm_core::rip::Question, bbs: &str) -> LoginPrompt {
        LoginPrompt {
            title: format!("{bbs} asks"),
            instructions: format!("For the RIPscrip variable {}", q.name),
            question: q.prompt.clone(),
            echo: true,
            field: TextField::new(&q.value, q.width),
            can_remember: false,
            remember: false,
            keychain: false,
            rip: true,
        }
    }

    pub fn handle_key(&mut self, key: Key, mods: Mods) -> LoginAction {
        match key {
            Key::Enter => return LoginAction::Answer(std::mem::take(&mut self.field.value)),
            Key::Escape => return LoginAction::Cancel,
            Key::Tab if self.can_remember => self.remember = !self.remember,
            _ => {
                self.field.handle_key(key, mods);
            }
        }
        LoginAction::None
    }

    pub fn takes(&self) -> Takes {
        if self.echo { Takes::Text } else { Takes::Secret }
    }

    /// Draw the dialog; returns the text cursor position.
    pub fn draw(&self, s: &mut Screen) -> (usize, usize) {
        let w = W.min(s.cols());
        let info: Vec<String> =
            self.instructions.lines().filter(|l| !l.trim().is_empty()).flat_map(|l| wrap(l, w - 6)).take(4).collect();
        let (x, y, w, h) = place(s, w, 7 + info.len() + usize::from(self.can_remember));
        let end = x + w - 1;
        let t = theme::current();
        frame(s, x, y, w, h, &truncate(&self.title, w.saturating_sub(8).max(4)), t.window.fg(), t.window.bg());
        let mut row = y + 2;
        for line in &info {
            label_to(s, x + 3, row, end, line, t.field_value.fg(), t.field_value.bg());
            row += 1;
        }
        text(s, x + 3, row, w - 6, &truncate(&self.question, w - 6), t.window_text.fg(), t.window_text.bg());
        let cursor = self.field.draw(s, x + 3, row + 1, w - 6, !self.echo, t.input.fg(), t.input.bg());
        row += 3;
        if self.can_remember {
            let mark = if self.remember { 'x' } else { ' ' };
            let kept = if self.keychain { "in the keychain" } else { "in the directory file" };
            let line = format!("[{mark}] Remember password {kept}   Tab");
            label_to(s, x + 3, row, end, &line, t.window_text.fg(), t.window_text.bg());
            spot(x + 3, row, w - 6, Key::Tab);
            row += 1;
        }
        key_line(s, x + 3, row, w - 6, "Enter log in   Esc cancel", t.keys, t.window_text);
        cursor
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample(can_remember: bool) -> LoginPrompt {
        LoginPrompt {
            title: "SSH login to bbs.example.com".into(),
            instructions: String::new(),
            question: "Password for guest:".into(),
            echo: false,
            field: TextField::new("", 500),
            can_remember,
            remember: false,
            keychain: true,
            rip: false,
        }
    }

    #[test]
    fn keys() {
        let m = Mods::default();
        let mut p = sample(true);
        for c in "pw".chars() {
            p.handle_key(Key::Char(c), m);
        }
        p.handle_key(Key::Tab, m);
        assert!(p.remember);
        assert!(matches!(p.handle_key(Key::Enter, m), LoginAction::Answer(a) if a == "pw"));
        assert!(matches!(p.handle_key(Key::Escape, m), LoginAction::Cancel));

        // Tab does nothing when remembering is not offered.
        let mut p = sample(false);
        p.handle_key(Key::Tab, m);
        assert!(!p.remember);
    }
}
