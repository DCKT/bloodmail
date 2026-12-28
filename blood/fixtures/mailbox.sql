BEGIN;
INSERT INTO labels(id, name, kind) VALUES ('INBOX', 'Inbox', 'system'), ('STARRED', 'Starred', 'system');
INSERT INTO sync_state(key, value) VALUES ('account', 'fixture@example.invalid');
INSERT INTO threads(id, subject, snippet, senders, last_date, message_count, unread_count)
VALUES ('welcome', 'Welcome to Bloodmail', 'Testing the Bloodmail demo.', 'Ada Lovelace',
    1780000000000, 1, 1);
INSERT INTO messages(id, thread_id, internal_date, snippet, subject, from_addr, to_addr, body_state, fts_key)
VALUES ('m1', 'welcome', 1780000000000, 'Testing the Bloodmail demo.', 'Welcome to Bloodmail',
    'Ada Lovelace <ada@example.invalid>', 'fixture@example.invalid', 1, 1780000000000 * 1024 + 1);
INSERT INTO message_labels(message_id, label_id) VALUES ('m1', 'INBOX'), ('m1', 'UNREAD');
INSERT INTO thread_labels(label_id, thread_id, last_date)
VALUES ('INBOX', 'welcome', 1780000000000), ('UNREAD', 'welcome', 1780000000000);
INSERT INTO bodies(message_id, text) VALUES ('m1', 'Testing the Bloodmail demo.');
INSERT INTO fts(rowid, subject, sender, recipients, body)
VALUES (1780000000000 * 1024 + 1, 'Welcome to Bloodmail', 'Ada Lovelace', 'fixture@example.invalid', 'Testing the Bloodmail demo.');
WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM seq WHERE i < 510)
INSERT INTO threads(id, subject, senders, last_date, message_count)
SELECT 'fixture-' || i, 'Fixture thread ' || i, 'Grace Hopper', 1779999999999 - i, 1 FROM seq;
INSERT INTO thread_labels(label_id, thread_id, last_date)
SELECT 'INBOX', id, last_date FROM threads WHERE id <> 'welcome';
INSERT INTO messages(id, thread_id, internal_date, subject, from_addr, to_addr, body_state, fts_key)
SELECT 'message-' || id, id, last_date, subject, 'Grace Hopper <grace@example.invalid>',
    'fixture@example.invalid', 1, last_date * 1024 + (rowid & 1023)
FROM threads WHERE id <> 'welcome';
INSERT INTO message_labels(message_id, label_id)
SELECT id, 'INBOX' FROM messages WHERE id <> 'm1';
INSERT INTO bodies(message_id, text)
SELECT id, 'A sample message for ' || subject || '.' FROM messages WHERE id <> 'm1';
INSERT INTO fts(rowid, subject, sender, recipients, body)
SELECT fts_key, subject, from_addr, to_addr, text
FROM messages JOIN bodies ON message_id = id WHERE id <> 'm1';
COMMIT;
