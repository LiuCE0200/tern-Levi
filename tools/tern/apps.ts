// Tern, Ghostty, kitty and iTerm2 set up alike for tools/tern/window-bench.ts (all four) and
// tools/tern/race-video.ts (Tern and Ghostty): Tern's baked profile (app/tern/src/profile.rs),
// opaque, which the others copy: SF Mono 13, 10 pt padding, ligatures on, a blinking block
// cursor, the same scrollback rows, and programs kept from the clipboard and from desktop
// notifications. None reads the user's config; everything else is each app's own default.
//
// SF Mono has no ligatures (its GSUB holds c2sc ccmp locl smcp ss03 ss04, no liga or calt), so
// turning them on changes nothing drawn. iTerm2 alone pays for it: it turns its GPU renderer off
// in a session with ligatures on, so its profile keeps them off, its default.

/** Tern's settings.json: defaults, opaque, `scrollback` rows, and nothing outside the window. */
export const ternSettings = (scrollback: number) => ({
   opacity: 100,
   blur: 0,
   scrollback_lines: scrollback,
   clipboard_write: 'deny',
   notifications: false,
   auto_update: false,
   ask_to_move: false,
   reconnect_hosts: false,
});

/** Ghostty's flags for the same setup on Tern's grid (`rows cols`), none of the user's config. */
export function ghosttyFlags(scrollback: number, grid: string) {
   const [rows, cols] = grid.split(' ');
   return [
      '--config-default-files=false',
      '--window-save-state=never',
      '--confirm-close-surface=false',
      '--quit-after-last-window-closed=true',
      '--auto-update=off',
      '--resize-overlay=never',
      '--font-family=SF Mono',
      '--font-size=13',
      '--font-feature=+calt',
      '--font-feature=+liga',
      '--window-padding-x=10',
      '--window-padding-y=10',
      '--cursor-style=block',
      '--cursor-style-blink=true',
      '--bold-color=bright',
      `--window-width=${cols}`,
      `--window-height=${rows}`,
      `--scrollback-limit-lines=${scrollback}`,
      '--scrollback-limit-bytes=unlimited',
      '--clipboard-read=deny',
      '--clipboard-write=deny',
      '--desktop-notifications=false',
      // A tty that looks like a password prompt would take the system's secure input and draw
      // an animated lock, which Tern has no counterpart of.
      '--macos-auto-secure-input=false',
   ];
}

/**
 * kitty's flags for the same setup on Tern's grid (`rows cols`), none of the user's config. Its
 * window size counts cells; ligatures are on by default; the cursor blinks on, as Tern's and
 * Ghostty's do, rather than stopping after 15 s of no typing.
 */
export function kittyFlags(scrollback: number, grid: string) {
   const [rows, cols] = grid.split(' ');
   const options = {
      font_family: 'SF Mono',
      font_size: 13,
      window_padding_width: 10,
      cursor_shape: 'block',
      cursor_stop_blinking_after: 0,
      initial_window_width: `${cols}c`,
      initial_window_height: `${rows}c`,
      remember_window_size: 'no',
      scrollback_lines: scrollback,
      // No write-* or read-* action: programs neither write nor read the clipboard.
      clipboard_control: 'no-append',
      filter_notification: 'all',
      confirm_os_window_close: 0,
      macos_quit_when_last_window_closed: 'yes',
      update_check_interval: 0,
      // It would rewrite how a shell it recognizes (the pane's bash) starts.
      shell_integration: 'disabled',
   };
   const flags = ['--config=NONE'];
   for (const name in options) flags.push('-o', `${name}=${options[name as keyof typeof options]}`);
   return flags;
}

/** The iTerm2 profile the benchmark makes: its GUID and name. */
export const ITERM_PROFILE = 'window-bench';

/**
 * iTerm2's whole preferences domain for the same setup on Tern's grid (`rows cols`), running
 * `command` (one path) in its one window, as JSON for `plutil`: the default profile a fresh
 * install makes from the app's DefaultBookmark.plist (which then reports xterm-256color), with
 * the setup on top; iTerm2's defaults otherwise. Its window opens wherever iTerm2 likes; the
 * profile lets the pane move it (CSI 3 ; x ; y t). No first-launch onboarding, tips or update
 * prompts, no quitting refused because the app ran briefly, and no window restored at launch.
 */
export function itermPrefs(app: string, scrollback: number, grid: string, command: string) {
   const [rows, cols] = grid.split(' ').map(Number);
   const plist = Bun.spawnSync(['plutil', '-convert', 'json', '-o', '-', `${app}/Contents/Resources/DefaultBookmark.plist`]);
   if (plist.exitCode !== 0) throw new Error(`${app}: no DefaultBookmark.plist: ${plist.stderr.toString().trim()}`);
   const profile = {
      ...JSON.parse(plist.stdout.toString()),
      Name: ITERM_PROFILE,
      Guid: ITERM_PROFILE,
      'Terminal Type': 'xterm-256color',
      'Normal Font': 'SFMono-Regular 13',
      'Non Ascii Font': 'SFMono-Regular 13',
      'Cursor Type': 2,
      'Blinking Cursor': true,
      Columns: cols,
      Rows: rows,
      'Scrollback Lines': scrollback,
      'Unlimited Scrollback': false,
      'Custom Command': 'Yes',
      Command: command,
      'Close Sessions On End': true,
      'Prompt Before Closing 2': 0,
      'Disable Window Resizing': false,
      // Notifications (OSC 9, bells) post to Notification Center.
      'BM Growl': false,
   };
   return {
      'New Bookmarks': [profile],
      'Default Bookmark Guid': ITERM_PROFILE,
      // Padding, points.
      TerminalMargin: 10,
      TerminalVMargin: 10,
      AllowClipboardAccess: false,
      OpenArrangementAtStartup: false,
      OpenNoWindowsAtStartup: false,
      NSQuitAlwaysKeepsWindows: false,
      QuitWhenAllWindowsClosed: true,
      PromptOnQuit: false,
      MinRunningTime: 0,
      SUEnableAutomaticChecks: false,
      SUAutomaticallyUpdate: false,
      SUHasLaunchedBefore: true,
      NoSyncOnboardingWindowHasBeenShown34: true,
      NoSyncTipsDisabled: true,
      NoSyncPermissionToShowTip: false,
   };
}
