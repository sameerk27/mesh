# Chat features: what to test

Everything on the branch `chat-basics`: the chat features Mesh lacked next to WhatsApp. CI runs the core's tests and builds the app, but **nobody has seen these screens on a phone yet**.

**Before you start**
- The database moves to version 10. A phone that ran this build can't go back to an older one, so make a backup first (Settings, Backup).
- Reactions, edits, deleting for everyone and timers need this build on both sides. With an older Mesh on the other side, a chat doesn't offer them, and Contact info says why; in a group, older apps ignore them.
- Parts 1 to 3 need one phone, though some of it needs a contact to show anything. Part 4 needs two phones.

## 1. One phone: looks and settings

1. Settings, Appearance: **Like the phone**, **Light**, **Dark**. Look at the chats list, a chat, contact info, a dialog, a QR code (dark on white, with a white edge) and the scanner in both: every text is readable. Close Mesh and open it again: no white flash in the dark.
2. Settings, You: add a photo, change it, remove it.
3. Chats list, long press on a chat: **Pin to the top**, **Archive**, **Mute notifications**. Archived chats sit behind a row in the list, and a new message brings one back.
4. Search, from the chats list and from a chat's menu: a result opens the chat at that message.
5. Type something, leave the chat, come back: the draft is still there, and the chats list shows it.
6. With the app lock on, leave a dialog open (Delete, for example), leave Mesh until it locks and come back: only the lock shows, and the dialog is still there after unlocking.

## 2. One phone: backup

1. Settings, Backup, **Back up automatically**: confirm it's you, pick a folder, enter a passphrase twice. A file `mesh-auto-….meshbackup` appears within a minute or so, and the row says when.
2. **How often** and **Change** (the folder) keep working after closing the app. A change of either makes a backup right away.
3. Delete or rename the folder in a file manager, then switch daily to weekly and back, or wait for the next backup: Mesh says what went wrong and, after three tries, notifies you.
4. Restore one of the files (part 4, last item).

## 3. One phone: writing

1. Photos: pick several at once, write a caption, send. Take one with **Camera** in the attachment menu, also with the phone on its side and rotation locked: it arrives upright. Then switch to **Video** there and record one, with the phone upright and on its side: it arrives upright and with sound.
2. Voice: record, delete one, send one, play it. Leaving Mesh or the chat while recording keeps what there is, waiting to be sent. Turning the phone goes on recording.
3. Share a photo, a file and a link from another app into Mesh.
4. Links in a message are underlined and open in the browser; the message's menu shows the address.
5. Press and hold on a photo, a file, a voice message's button and a quote: the message's menu opens.
6. Scroll up in a long chat, open a photo and go back: the chat is where it was. The same after turning the phone, also in the middle of a reply or an edit.
7. **+**, **Send my code in a message**, to a notes app or to yourself: a few words, then a code of letters and digits. Copy the whole message and paste it with **Paste a code I was sent**: "That is your own card" means that Mesh found the code in it.
8. Tap a GIF and a sticker in the keyboard (Gboard: the smiley, then GIF or stickers), and a copied picture in its clipboard: Mesh asks before sending and shows all of it. The GIF then plays in the chat and full screen. Typing goes on as before, also with word suggestions and by swiping.
9. The same while editing a message: Mesh says to finish editing first, and sends nothing.
10. Turn off animations in Android's settings and open the chat again: the GIF stands still, with "GIF" on it. Full screen, it plays.
11. In a group with somebody else in it, type **@**: the members are listed above the message box, and typing on narrows the list. Pick one: the name turns green, and writing goes on behind it. The same in a photo's caption, and in the middle of a text.
12. Tap the name in the sent message: a contact's info opens; for somebody who isn't a contact, their name and ID. A long press offers the same as "Who is …?".
13. Edit the message: the name still stands out, and works after saving.

## 4. Two phones

| What | Expect |
|---|---|
| Add each other from afar: one sends their code through another app, the other pastes the whole message and taps **Send my code** | Both are added, unverified, and can chat |
| Write to someone who hasn't added you | Under the waiting message: **Send … my code**. It goes away once they answer |
| Reply, also to a photo or a voice message | The quote shows on both; tapping it jumps there |
| Send a GIF, a moving sticker and one that stands still | They look the same on the other phone, and the first two move there. An older Mesh shows their first picture |
| React, change it, take it back | The pill under the message follows on both; no notification |
| **Edit** within 2 days | "Edited" on both, in the quote of a reply and in a notification that is still there |
| **Delete for everyone** within 2 days | "This message was deleted" on both; the photo is gone from the other phone too |
| The other phone is off while you edit or delete | It catches up when it comes back |
| Contact info, Disappearing messages, 1 hour | A line in the chat on both; messages go after an hour, earlier ones stay |
| Forward text, a photo and a voice message, to a contact and a group | They arrive; nothing says they were forwarded |
| Profile photo | The contact sees it; someone whose request isn't accepted doesn't |
| **Reply** and **Mark as read** in a notification | Work with the app closed; missing while the app lock is on |
| Settings, Privacy: read receipts off | The other side sees "delivered", not "read"; you don't see theirs either |
| Mute a contact | Messages arrive without a notification |
| The same in a group of three | Only the author can edit or delete; only an admin sets the timer |
| In the group, A mentions B with **@** | B's notification says "A mentioned you", and B's name stands out on a coloured ground; C's is an ordinary one. With an older Mesh, both see the name as text |
| B mutes the group; A mentions B again. Then with **Except when I'm mentioned** on, in B's group info | Silent the first time. The second time B is notified, but not of A's other messages |
| Three phones without a node, where A has B and C as contacts but B and C don't have each other: A makes a group with both | Both can join. Group info on B says that C gets the messages through A |
| B and C write there, also a photo, with all three online | Each message arrives once and ends as "Delivered". The photo loads on C once A has loaded it |
| The same with A offline | It waits, and arrives after A is back |
| A leaves the group | Group info on B says that C doesn't get the messages. After B and C add each other, what waited arrives |
| Restore a backup that is some messages old, after erasing Mesh on that phone | Same identity and chats. The contact can write first and is understood, also what they wrote while Mesh was erased; a group renamed meanwhile gets its new name by itself; a group message from the restored phone arrives |

## 5. Known limits

- A voice message can't be played before sending, and recording shows no sound level.
- The camera takes photos only, no video.
- Someone who only shares a group with you sees your initial, not your photo.
- Lines such as "Alice changed the timer" are stored in English.
- A search result very far back in a chat may say that it is too far back.
- Automatic backups wait while the battery or the storage is low.
- While a backup is being written, chats may load slowly; with photos and files in it, for longer.
- Sharing several files into Mesh: on Android 11 and older, leaving Mesh with Back before they are sent may lose the ones it hadn't read yet. The chat says so.
- A backup doesn't bring back messages and contacts from after it was made.
- It brings back the app's connection, preview and download settings, but not the app lock, automatic backups, push, the theme or "Help the network": those are set up again on each phone.

## 6. For the review

The parts where a mistake would cost most:
- `crates/mesh-core/src/changes.rs`: who may change what (only the author, within 2 days; the admin for a group's timer), and changes that arrive before their message.
- `crates/mesh-store/src/migrate.rs`: the move to version 10, on a copy of a real database.
- `crates/mesh-core/src/backup.rs` and `settle_after_restore` in `core.rs`: no chain is used twice after a restore.
- `android/…/core/AutoBackup.kt`: where the passphrase lies, and which files it deletes.
- `android/…/core/Notifier.kt` and `ReplyReceiver`: nothing deleted or hidden stays readable in a notification.
- `android/…/ShareActivity.kt`: what other apps can hand to Mesh.
