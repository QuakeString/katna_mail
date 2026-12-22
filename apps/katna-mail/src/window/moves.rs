// SPDX-License-Identifier: GPL-3.0-or-later

//! Where Report spam, Not spam, Move to Inbox and Undo put mail. A list
//! of All Accounts and search results hold mail of several accounts, and
//! the daemon refuses to move a message to another account's folder, so
//! the folder is looked up by the account each message is in, never by the
//! account on show.

use katna_core::AccountId;
use katna_store::{FolderId, MessageId};

use crate::daemon::Command;
use crate::data::Mail;
use crate::sidebar::{Role, Tree};

/// Moves `ids` to the `role` folder of the account each is in; `None`
/// when one of those accounts has no such folder.
pub(super) fn to_role(mail: &Mail, tree: &Tree, ids: &[MessageId], role: Role) -> Option<Command> {
    let moves = mail
        .by_account(ids)
        .into_iter()
        .map(|(account, ids)| Some(Command::Move(ids, tree.role_folder(account, role)?)))
        .collect::<Option<Vec<_>>>()?;
    one(moves)
}

/// Those of `ids` in a folder with `role`: "Not spam" on a conversation
/// takes back what is in Spam, not the replies in Sent.
pub(super) fn in_role(
    mail: &Mail,
    tree: &Tree,
    mut ids: Vec<MessageId>,
    role: Role,
) -> Vec<MessageId> {
    ids.retain(|id| has_role(mail, tree, *id, &[role]));
    ids
}

/// `ids` without the user's own sent mail and drafts, which are not spam
/// when the conversation they are in is; all of them when nothing else is
/// left.
pub(super) fn received(mail: &Mail, tree: &Tree, ids: Vec<MessageId>) -> Vec<MessageId> {
    let received: Vec<MessageId> = ids
        .iter()
        .copied()
        .filter(|id| !has_role(mail, tree, *id, &[Role::Sent, Role::Drafts]))
        .collect();
    if received.is_empty() { ids } else { received }
}

fn has_role(mail: &Mail, tree: &Tree, id: MessageId, roles: &[Role]) -> bool {
    mail.message_folders(id)
        .into_iter()
        .any(|f| tree.node(f).is_some_and(|n| roles.contains(&n.role)))
}

/// Whether deleting `ids` is for good: each is in its account's Trash
/// already, or its account has none.
pub(super) fn deletes_for_good(mail: &Mail, ids: &[MessageId]) -> bool {
    mail.by_account(ids).into_iter().all(|(account, ids)| {
        mail.trash_folder(account).is_none_or(|trash| {
            ids.iter()
                .all(|id| mail.message_folders(*id).contains(&trash))
        })
    })
}

/// What undoes moving `ids` to the folder `to` names for their account:
/// each goes back where it was, on Gmail to a label rather than All Mail.
pub(super) fn back(
    mail: &Mail,
    tree: &Tree,
    ids: &[MessageId],
    to: impl Fn(AccountId) -> Option<FolderId>,
) -> Option<Command> {
    let mut back: Vec<(FolderId, Vec<MessageId>)> = Vec::new();
    for (account, ids) in mail.by_account(ids) {
        let (to, all_mail) = (to(account), tree.role_folder(account, Role::All));
        for id in ids {
            let Some(from) = mail
                .message_folders(id)
                .into_iter()
                .filter(|f| Some(*f) != to)
                .min_by_key(|f| Some(*f) == all_mail)
            else {
                continue;
            };
            match back.iter_mut().find(|(folder, _)| *folder == from) {
                Some((_, ids)) => ids.push(id),
                None => back.push((from, vec![id])),
            }
        }
    }
    one(back
        .into_iter()
        .map(|(folder, ids)| Command::Move(ids, folder))
        .collect())
}

/// `moves` as one command; `None` when there are none.
fn one(mut moves: Vec<Command>) -> Option<Command> {
    match moves.len() {
        0 | 1 => moves.pop(),
        _ => Some(Command::Several(moves)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use katna_core::{AccountKind, Paths};
    use katna_store::{Added, FolderRole, MessageFlags, Mode, NewMessage, Store};

    use super::*;

    /// Two made-up accounts, each with an inbox, Spam, Sent and Trash.
    struct Rig {
        _tmp: tempfile::TempDir,
        mail: Mail,
        tree: Tree,
        folders: HashMap<(usize, FolderRole), FolderId>,
        /// A message in each inbox, and of the second account a sent one
        /// and one in Trash.
        inbox: [MessageId; 2],
        sent: MessageId,
        trashed: MessageId,
    }

    fn rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(tmp.path());
        let mut store = Store::open(&paths, Mode::ReadWrite).unwrap();
        let accounts = ["ada@example.org", "kay@example.net"].map(|address| {
            store
                .add_account(AccountKind::Imap, address, address)
                .unwrap()
                .id
        });
        let mut folders = HashMap::new();
        let mut batch = store.mail_batch().unwrap();
        for (n, account) in accounts.iter().enumerate() {
            for (path, role) in [
                ("INBOX", FolderRole::Inbox),
                ("Spam", FolderRole::Junk),
                ("Sent", FolderRole::Sent),
                ("Trash", FolderRole::Trash),
            ] {
                let id = batch.upsert_folder(*account, path, Some(role)).unwrap();
                folders.insert((n, role), id);
            }
        }
        let mut add = |n: usize, role, subject: &str| {
            let raw = format!("From: shop@example.com\r\nSubject: {subject}\r\n\r\nHi\r\n");
            let message = NewMessage {
                raw: raw.as_bytes(),
                message_id_hdr: None,
                subject: Some(subject),
                date: Some(989_858_340),
                flags: MessageFlags::empty(),
                has_attachments: false,
                list_id: None,
                snippet: None,
                participants: &[],
                in_reply_to: None,
                references: &[],
                category: None,
            };
            let folder = folders[&(n, role)];
            let Added::Message(id) = batch.add_message(accounts[n], folder, &message).unwrap()
            else {
                panic!("expected a new message");
            };
            id
        };
        let inbox = [
            add(0, FolderRole::Inbox, "One"),
            add(1, FolderRole::Inbox, "Two"),
        ];
        let sent = add(1, FolderRole::Sent, "Three");
        let trashed = add(1, FolderRole::Trash, "Four");
        batch.commit().unwrap();
        drop(store);
        let mail = Mail::open(&paths).unwrap();
        let tree = Tree::build(&mail.accounts(), &mail.folders(), &HashMap::new());
        Rig {
            _tmp: tmp,
            mail,
            tree,
            folders,
            inbox,
            sent,
            trashed,
        }
    }

    #[test]
    fn spam_goes_to_the_spam_folder_of_the_mails_own_account() {
        let r = rig();
        let [one, two] = r.inbox;
        let junk = |n| r.folders[&(n, FolderRole::Junk)];
        assert_eq!(
            to_role(&r.mail, &r.tree, &[two], Role::Junk),
            Some(Command::Move(vec![two], junk(1))),
            "mail of the second account"
        );
        assert_eq!(
            to_role(&r.mail, &r.tree, &[one, two], Role::Junk),
            Some(Command::Several(vec![
                Command::Move(vec![one], junk(0)),
                Command::Move(vec![two], junk(1)),
            ])),
            "mail of both at once"
        );
    }
    #[test]
    fn an_account_without_the_folder_moves_nothing() {
        let r = rig();
        assert_eq!(to_role(&r.mail, &r.tree, &r.inbox, Role::Archive), None);
    }

    #[test]
    fn undo_puts_mail_back_in_its_own_account() {
        let r = rig();
        let [one, two] = r.inbox;
        let inbox = |n| r.folders[&(n, FolderRole::Inbox)];
        assert_eq!(
            back(&r.mail, &r.tree, &[one, two], |a| {
                r.tree.role_folder(a, Role::Junk)
            }),
            Some(Command::Several(vec![
                Command::Move(vec![one], inbox(0)),
                Command::Move(vec![two], inbox(1)),
            ]))
        );
    }

    #[test]
    fn own_replies_are_not_reported() {
        let r = rig();
        let two = r.inbox[1];
        assert_eq!(received(&r.mail, &r.tree, vec![two, r.sent]), [two]);
        // Only sent mail was picked: it is what was meant.
        assert_eq!(received(&r.mail, &r.tree, vec![r.sent]), [r.sent]);
        assert_eq!(
            in_role(&r.mail, &r.tree, vec![two, r.sent], Role::Inbox),
            [two]
        );
    }

    #[test]
    fn deleting_is_for_good_by_each_mails_own_trash() {
        let r = rig();
        // The first account's Trash says nothing of the second's mail.
        assert!(deletes_for_good(&r.mail, &[r.trashed]));
        assert!(!deletes_for_good(&r.mail, &[r.trashed, r.inbox[0]]));
        assert!(!deletes_for_good(&r.mail, &[r.inbox[1]]));
    }
}
