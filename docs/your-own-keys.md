# Your own Google and Apple Music keys

pOSidian ships no keys for Google's or Apple's services. A key belongs to the developer account
that made it: Google ties its quota and its consent screen to it, and Apple ties it to a paid
membership. So each phone's owner makes their own, once, and it stays on their phone. This page
says how, for:

- **Google:** Accounts' Google sign-in, which Mail, Calendar, Contacts and Notes use;
- **Apple Music:** the Music app.

Both go in your home folder on the phone (`~`: `/home/` and your user name). Copy them there
over SSH (`scp`), or put them on the microSD card and move them with Files.

## Google: an OAuth client

Accounts signs in to Google with the standard flow for installed apps: Google's sign-in page in
the browser, a one-time code returned to the phone itself (`http://127.0.0.1:<port>`), and
tokens kept in `~/.config/titan-accounts`. It needs an OAuth client of your own.

1. Open the [Google Cloud console](https://console.cloud.google.com/) with the Google account
   you'll sign in with, and create a project (any name, for example "My Titan Pocket").
2. **APIs & Services → Library**: turn on the APIs for what you'll use.

   | For | Turn on | Accounts asks for |
   |---|---|---|
   | Mail (Gmail over IMAP and SMTP) | nothing: IMAP needs no API | `https://mail.google.com/` |
   | Calendar | Google Calendar API | `calendar.events`, `calendar.readonly` |
   | Contacts | CardDAV API | `carddav` |
   | Notes (Google Keep) | Google Keep API | `keep` |

   Google offers the Keep API to Google Workspace accounts only; with a personal Gmail account,
   leave Keep off and keep notes in Mail's Notes folder or on a CalDAV server instead.
3. **APIs & Services → OAuth consent screen**:
   - User type **External**; an app name and your email address are enough.
   - **Publishing status:** while it says *Testing*, Google ends your sign-in after 7 days and
     Accounts will ask you to sign in again. Press **Publish app** to make it *In production*.
     Google doesn't review an app only you use: at sign-in it warns that "Google hasn't verified
     this app"; choose **Advanced**, then **Go to (your app's name)**.
   - While it's in *Testing*, add your own address under **Test users**, or sign-in is refused.
4. **APIs & Services → Credentials → Create credentials → OAuth client ID**, type
   **Desktop app**. Download its JSON.
5. Put that file on the phone as `~/.config/titan-accounts/client.json`, readable by you only:

   ```sh
   scp client_secret_*.json YOU@PHONE:.config/titan-accounts/client.json
   ssh YOU@PHONE chmod 600 .config/titan-accounts/client.json
   ```

   Calendar and Mail also look for the same file in `~/.config/titan-calendar` and
   `~/.config/titan-mail`; one copy in `titan-accounts` is enough.
6. **Settings → Accounts → Add → Google**, turn on what you want and sign in. Google's page
   opens in the browser; when it's done, the phone takes the code and the browser can close.

A Desktop app client's "secret" isn't secret (Google says so for installed apps), but the tokens
Accounts gets with it are yours: they stay on the phone, in files only you can read.

## Apple Music: a MusicKit key

The Music app plays Apple Music through MusicKit, Apple's player for the web. MusicKit needs two
things: a **developer token**, which the phone signs with your own MusicKit key, and your
**Apple ID**, signed in once in Music. You need:

- an **Apple Music** subscription, for the Apple ID you'll listen with;
- an **Apple Developer Program** membership (paid, yearly) for the key. Apple gives MusicKit
  keys only to members. The membership can be on another Apple ID than the one you listen with.

### Making the key

1. Sign in at [developer.apple.com/account](https://developer.apple.com/account).
2. **Certificates, Identifiers & Profiles → Identifiers → +**, choose **Media IDs**, and register
   one with **MusicKit** checked (its identifier can be anything of yours, like
   `com.yourname.music`).
3. **Keys → +**: name the key, check **Media Services (MusicKit, ShazamKit, Apple Music Feed)**,
   **Configure** it with the Media ID from step 2, then **Continue** and **Register**.
4. **Download** the key: a file named `AuthKey_<KEY ID>.p8`. Apple lets you download it only
   once; keep a copy somewhere safe. The **Key ID** is the 10 characters in its name.
5. Your **Team ID** is under **Membership details** (10 characters).

### Putting it on the phone

Music reads both from `~/.config/titan-music`:

```sh
ssh YOU@PHONE mkdir -p .config/titan-music
scp AuthKey_ABCDE12345.p8 YOU@PHONE:.config/titan-music/
ssh YOU@PHONE 'echo "{\"team_id\": \"YOURTEAMID\"}" > .config/titan-music/config.json; chmod 600 .config/titan-music/*'
```

Keep the file's name as Apple gave it: Music takes the Key ID from it. (If you rename it, add
`"key_id": "ABCDE12345"` to `config.json`.) The key itself never leaves the phone: Music signs a
token with it at each start, valid for 12 hours, and only the token goes to Apple.

### Widevine

Apple's streams are encrypted, and off Apple's own devices the only decryptor MusicKit works
with is Google's **Widevine**, a closed module pOSidian can't include. Music's player looks for
it in `/var/lib/widevine/WidevineCdm` (it survives system updates). It comes inside Google
Chrome's arm64 package for Linux (Google's terms for Chrome apply); only its `WidevineCdm`
folder is needed, and Chrome itself isn't installed. On the phone, as root:

```sh
cd /tmp
curl -LO https://dl.google.com/linux/direct/google-chrome-stable_current_arm64.deb
dpkg-deb -x google-chrome-stable_current_arm64.deb chrome
mkdir -p /var/lib/widevine
cp -r chrome/opt/google/chrome/WidevineCdm /var/lib/widevine/
rm -rf chrome google-chrome-stable_current_arm64.deb
```

### Signing in

Open **Music**. With the key in place it starts its player; the first time, it asks you to sign
in with your Apple ID in a window of its own. MusicKit remembers it after that.

## YouTube Music and Spotify

They're built into Music but paused, so Music offers Apple Music alone. When they're back:
YouTube Music uses the same Google client as Accounts (turn on the **YouTube Data API v3** in its
project), and Spotify needs a Client ID of your own from Spotify's developer dashboard, in
`~/.config/titan-music/spotify.json` as `{"client_id": "..."}`, and Spotify Premium.
