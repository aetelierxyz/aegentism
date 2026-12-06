const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

pub fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(ALPHABET[(value % 36) as usize]);
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIds {
    prefix: String,
    next: u64,
}

impl ClientIds {
    pub fn new(start_ms: u64) -> ClientIds {
        ClientIds {
            prefix: format!("amm{}", base36(start_ms)),
            next: 0,
        }
    }

    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    fn take(&mut self) -> u64 {
        let value = self.next;
        self.next += 1;
        value
    }

    pub fn grid(&mut self, level: u32) -> String {
        let seq = self.take();
        format!("{}-g{}-{}", self.prefix, level, base36(seq))
    }

    pub fn closing(&mut self) -> String {
        let seq = self.take();
        format!("{}-c-{}", self.prefix, base36(seq))
    }

    pub fn backstop(&mut self) -> String {
        let seq = self.take();
        format!("{}-b-{}", self.prefix, base36(seq))
    }

    pub fn owns(&self, client_id: &str) -> bool {
        client_id
            .strip_prefix(self.prefix.as_str())
            .is_some_and(|rest| rest.starts_with('-'))
    }
}
