//! Group membership and sender authorization do not select an installation.
//! Require an explicit, unambiguous bot address before interpreting a command.

use super::*;

#[derive(Deserialize)]
pub(super) struct BotIdentity {
    id: i64,
    username: String,
    #[serde(default)]
    active_usernames: Vec<String>,
}

impl BotIdentity {
    fn owns(&self, name: &str) -> bool {
        self.username.eq_ignore_ascii_case(name)
            || self
                .active_usernames
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(name))
    }
}

pub(super) fn link_command(message: &TelegramAgentMessage) -> Option<&'static str> {
    // In a private reply the whole message belongs to the conversation.
    // Standalone /start and /stop still manage the account link.
    if message.chat_type == "private" && message.reply_to_message_id.is_some() {
        return None;
    }
    let mut words = message.text.as_deref()?.split_whitespace();
    let first = words.next()?;
    let token = if first.starts_with('@') && message.chat_id < 0 {
        words.next()?
    } else {
        first
    };
    match token.split('@').next()? {
        "/start" => Some("/start"),
        "/stop" => Some("/stop"),
        _ => None,
    }
}

#[derive(Default)]
struct Recipients {
    own: bool,
    other: bool,
}

impl Recipients {
    fn add(&mut self, ours: bool) {
        if ours {
            self.own = true
        } else {
            self.other = true
        }
    }

    fn from_message(message: &TelegramAgentMessage, bot: &BotIdentity) -> Self {
        let mut recipients = Self::default();
        if let Some(sender) = message.raw.pointer("/reply_to_message/from")
            && (sender["is_bot"] == true || sender["id"] == bot.id)
        {
            recipients.add(sender["id"] == bot.id);
        }
        for (body, entities) in [("text", "entities"), ("caption", "caption_entities")] {
            let Some(text) = message.raw[body].as_str() else {
                continue;
            };
            // Even when another entity covers the command token, a command's
            // explicit suffix must never be overridden by a reply or mention.
            if let Some(command) = text.split_whitespace().next()
                && command.starts_with('/')
                && let Some((_, name)) = command.split_once('@')
            {
                recipients.add(bot.owns(name));
            }
            if let Some(entities) = message.raw[entities].as_array() {
                // Telegram specifies entity offsets and lengths in UTF-16 code
                // units, including for captions containing emoji.
                let units: Vec<_> = text.encode_utf16().collect();
                for entity in entities {
                    match entity["type"].as_str() {
                        Some("text_mention") if entity["user"]["is_bot"] == true => {
                            recipients.add(entity["user"]["id"] == bot.id)
                        }
                        Some("mention" | "bot_command") => {
                            let start = entity["offset"].as_u64().unwrap_or(u64::MAX) as usize;
                            let len = entity["length"].as_u64().unwrap_or_default() as usize;
                            let Some(token) = units
                                .get(start..start.saturating_add(len))
                                .and_then(|u| String::from_utf16(u).ok())
                            else {
                                recipients.add(false);
                                continue;
                            };
                            if let Some((_, name)) = token.split_once('@') {
                                recipients.add(bot.owns(name));
                            }
                        }
                        _ => {}
                    }
                }
            } else {
                // Some transports and older inbox rows omit entity metadata.
                // Match complete addresses and command suffixes, never emails.
                static ADDRESS: std::sync::LazyLock<regex::Regex> =
                    std::sync::LazyLock::new(|| {
                        regex::Regex::new(r"(?:^|[\s(\[,;:])(?:/[A-Za-z0-9_]+)?@([A-Za-z0-9_]+)")
                            .unwrap()
                    });
                for hit in ADDRESS.captures_iter(text) {
                    recipients.add(bot.owns(&hit[1]));
                }
            }
        }
        recipients
    }
}

impl TelegramService {
    pub(super) async fn route_message(
        &self,
        message: TelegramAgentMessage,
        bot: &mut Option<BotIdentity>,
        direct: bool,
    ) -> Result<(), ProtocolError> {
        let private = message.chat_type == "private"
            && message.chat_id > 0
            && message.sender_id == Some(message.chat_id);
        let command = link_command(&message);
        if message.raw.get("sender_chat").is_some()
            || message.raw.pointer("/from/is_bot") == Some(&Value::Bool(true))
        {
            return Ok(());
        }
        // A private /start is how an unlinked person obtains a link code.
        // In groups even link commands require an authorized group and owner.
        if !(private && command.is_some()) {
            let settings=self.inner.database.read(|db| {
                db.query_row("SELECT chat_allowlist::text FROM agent_runtime_settings WHERE singleton=1 AND enabled",[],|row|row.get::<_,String>(0)).optional().map_err(DatabaseError::from)
            }).map_err(database_error)?;
            let Some(ids) = settings.and_then(|s| serde_json::from_str::<Vec<i64>>(&s).ok()) else {
                return Ok(());
            };
            if !self.authorized_sender(&message, &ids)? {
                return Ok(());
            }
        }
        if !self.addressed_to_bot(&message, bot).await? {
            return Ok(());
        }
        self.blocking(direct, move |service| {
            if let Some(command) = command {
                return service.handle_message(
                    message.chat_id,
                    command,
                    message.chat_label.as_deref().unwrap_or_default(),
                );
            }
            service.ingest_agent_message(&message)
        })
        .await
    }

    pub(crate) async fn addressed_to_agent(
        &self,
        message: &TelegramAgentMessage,
    ) -> Result<bool, ProtocolError> {
        self.addressed_to_bot(message, &mut None).await
    }

    async fn addressed_to_bot(
        &self,
        message: &TelegramAgentMessage,
        bot: &mut Option<BotIdentity>,
    ) -> Result<bool, ProtocolError> {
        if message.chat_type == "private" {
            let tagged = link_command(message).is_some()
                && message
                    .text
                    .as_deref()
                    .and_then(|s| s.split_whitespace().next())
                    .is_some_and(|command| command.contains('@'));
            if !tagged {
                return Ok(true);
            }
        }
        if bot.is_none() {
            let http = self
                .inner
                .http
                .as_ref()
                .ok_or_else(|| telegram_unavailable("Telegram bot unavailable."))?;
            let result = http
                .call(TelegramMethod::GetMe, json!({}), SEND_TIMEOUT)
                .await
                .map_err(|_| telegram_unavailable("Telegram bot identity unavailable."))?;
            *bot = Some(
                serde_json::from_value::<BotIdentity>(result)
                    .ok()
                    .filter(|identity| identity.id > 0 && !identity.username.is_empty())
                    .ok_or_else(|| telegram_unavailable("Invalid Telegram bot identity."))?,
            );
        }
        let bot = bot.as_ref().expect("authenticated bot identity");
        let recipients = Recipients::from_message(message, bot);
        if recipients.other && !recipients.own {
            return Ok(false);
        }
        let only_address = message
            .text
            .as_deref()
            .is_some_and(|text| text.split_whitespace().all(|word| word.starts_with('@')));
        if recipients.own && !recipients.other && !only_address {
            return Ok(true);
        }
        if message.chat_id < 0 {
            self.enqueue(message.chat_id,&format!("Which bot should act, and what should it do? For this server, address only @{} or reply to this message.",bot.username))?;
        }
        Ok(false)
    }
}
