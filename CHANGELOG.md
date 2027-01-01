# CAD Studio changelog

## 1.4.4 (not released yet)

- Escape stops the agent or a build also while you are typing in the message box. Your text stays.
- A file dropped on the chat is only ever copied, so the program it comes from keeps its own.
- The chat no longer starts over when a network drive, such as a mounted Google Drive, returns an empty file. CAD Studio keeps a second copy and reads that.
- The unsent message is saved less often while you type, which makes far fewer uploads on such a drive.

## 1.4.3 (2026-12-30)

- Restore and Send Now are buttons.
- Buttons and spacing follow the density set in COSMIC.
- Problems are written to the system log.

## 1.4.2 (2026-12-27)

- Messages in plain words.
- In a narrow drawing pane, Open in Viewer is an icon and is no longer cut off.
- CAD Studio has a new icon and the ID dev.kuiperbelt.CadStudio. Settings, recent projects, window state and a pin in the dock stay. In the Flatpak, the Python setup stays too.
- The first setup has a Cancel button. When a download sends nothing for 30 seconds it says so and offers Try Again.
- Trying the setup again keeps what was already downloaded.
- The setup gives the right size: about 340 MB to download and 1.1 GB on disk.
- Build right after opening a project waits for the setup check, instead of saying Python setup is required.
- Closing CAD Studio during the setup no longer gets a message about broken Python packages the next time; it offers to install.
- Show Details opens at the newest line, where the reason is.
- When the first setup fails, it says why in plain words, such as a lost internet connection or a full disk. The technical text is under Show Details.
- Install on first start works on a computer without uv or Python 3.10 to 3.13, such as a new Ubuntu or Pop!_OS 26.04. CAD Studio downloads what it needs into its own folder.
- A value typed in Parameters is built on Return and when you leave the field. Escape drops it. Return in other fields no longer goes to the chat box.
- A change that does not build no longer gets a green tick or a version. The part shown says it is the last one that worked, and Export and Open in Slicer ask first. They wait while a turn or a build is running.
- Stop, closing and quitting leave your part as it was before the message. If CAD Studio dies mid-message, the next open puts the part back, unless it was changed since. Closing a project that is still working asks first.
- When a stop or a failed build replaces files in output/, they are kept in .cadstudio/replaced/. Files you saved there stay; those saved or changed during a stopped message that built are in .cadstudio/replaced/ too.
- A damaged conversation is kept as a file and you are told. One that cannot be read just now is not written over.
- Going back to a version changes the part and leaves the conversation whole. If it fails, your script stays.
- A damaged or unreadable project file is never written over.
- Reinstall also downloads the Python installer again.
- A message you have typed but not sent is still there after closing the project.
- When Claude Code is not installed and Codex is, or the other way around, CAD Studio uses the one that is there. The missing-program sheet says which account you need and leads to other AI programs.
- Open in Slicer says when no slicer is installed, and leads to COSMIC Store or the file. Programs that only preview 3MF files no longer count as a slicer.
- Escape while you type leaves the field, and with the version list or the issue list open it closes that. Neither stops the agent any more.
- A version says what changed and when, such as "Width 23 mm" at 10:41. The current one has a check mark, and Model > Versions opens the list.
- Opening a folder that is not a CAD Studio project asks before it makes one there.
- Settings and setup use plainer words, with one short line under a setting. The Python page is now part of Advanced.
- During the setup the progress bar keeps moving, and a download of known size shows its megabytes.
- Closing the last window or quitting during the setup asks first.
- Check in Settings can be canceled.
- .cadstudio/replaced/ keeps only the newest 50 scripts and the newest five copies of the output files.
- A project opens with the cursor in the message box, and Ctrl+comma there opens Settings.
- The header says "Setup not finished", not "Ready", while the modeling tools are missing.
- Return on the Quit question keeps CAD Studio working.
- Parameters read as words, such as "Lid clearance".
- The empty drawing no longer repeats the hint of the empty model, and the message box's hint is no longer cut off.

## 1.4.1 (2026-12-24)

- Open in Slicer keeps every setting of your own filament presets when a project uses two or more filaments. Settings that only one of them had were left out, and the slicer showed that preset as modified.

## 1.4.0 (2026-12-24)

- Project Settings, in the Model menu, holds the project's printer, a printer for each plate and the filament types.
- Give a plate its own printer. Open in Slicer then opens one slicer project for each printer, in that printer's slicer. Printers that fit the plate are listed first.
- The agent says which filament type each color prints in. Change it for all colors or for one, or set a default in Settings. Open in Slicer chooses those filaments.
- Open in Slicer says when two filaments on a plate print at temperatures too far apart for OrcaSlicer, such as PETG and TPU.
- Open in Slicer asks which printer to use when the project has none, and keeps the answer.
- The default printer in Settings is chosen from the printers set up in OrcaSlicer and Bambu Studio, or entered by hand.
- The Python helper ends when the app does, even after a crash.
- CAD Studio runs once, with a window for each project. Start it again for the welcome window and open the next project there. Two projects use about a third less memory than before.
- A project that is already open comes to the front when you choose it again.
- Quit asks first while the agent or a build is working.
- Closing one project from the dock or with Super+Q leaves the others open.
- Start CAD Studio after an update while the old version is still open, and the welcome window says to quit it first.
- The page menu of the drawings is no longer covered by its own hint.

## 1.2.1 (2026-12-24)

- Voice typing and input methods such as Fcitx work in the text fields.
- Escape closes an open menu. With the animation speed, drawing page or version compare menu open, it stopped the agent instead.
- The chat stays where it was when a window such as "Claude Code not found" opens or closes over it.
- Open in Slicer chooses a filament that fits the printer. For many Creality printers, such as the K2 Plus and K1C, OrcaSlicer showed the name of another filament.

## 1.2.0 (2026-12-24)

- The Plate view shows several plates: `plate-2.3mf`, `plate-3.3mf` and so on, and the plates of Bambu Studio and OrcaSlicer projects in `output/`. Choose one in the Parts card.
- Each project has its own printer. Choose it in the Parts card or when you create the project: one set up in OrcaSlicer or Bambu Studio, or one you enter by hand.
- The project's printer sets the bed in the Plate view and what the agent designs for. The Plate view names parts that are too tall for it.
- Set how many filaments the printer can load at once. A plate with more colors than that is named in the Plate view and by Open in Slicer.
- Open in Slicer uses the project's printer and its slicer, OrcaSlicer included.
- Choose the slicer that Open in Slicer uses otherwise, in Settings.
- A slicer that does not start is reported after 10 seconds, and Open in Slicer works again.
- Open in Slicer opens the file chosen in the Plate view.
- With Bambu Studio chosen and the printer model set, Open in Slicer opens all the numbered plates as one project. A project you have saved changes into is not overwritten.
- The Plate view names parts that are past the edge of the bed, above or below it, or overlapping.
- Colors painted on whole triangles in the slicer show in the Plate view.

## 1.1.0 (2026-12-23)

- Running out of graphics memory no longer closes the app in most cases. The model is drawn without smoothed edges, or a notice says that parts are missing until there is room again.
- The Done button in the component setup window is no longer cut off when Details is open.
- The package now includes the licenses of the libraries and fonts built into it.

## 1.0.4 (2026-12-22)

- Use Gemini CLI, or another agent that speaks the Agent Client Protocol, besides Claude Code and Codex. It may ask permission for an action, and you answer in the chat.
- Setup installs a version of build123d that CAD Studio works with. Environments made since December 4 may have a newer one, which can make drawings fail or slow. The app offers to replace it.
- New projects start in your home folder when there is no Documents folder.
- The message about a missing Python no longer suggests a macOS command.
- While a sheet such as Settings is open, keys no longer reach the window behind it.
- A Keyboard Shortcuts window (Ctrl+?), and About at the end of the View menu.
- `cad-studio --help`, a user manual and a man page.
- Fixed a possible crash when quitting.

## 1.0.3 (2026-12-19)

- Messages you queue while Claude Code or Codex is working are sent together when it finishes.
- After Stop or an error, the next message you send takes the queued ones with it.
- The setup text no longer calls your computer a Mac.

## 1.0.2 (2026-12-19)

- A Flatpak package.
- Builds no longer fail right after the app starts on a busy computer.
- When Claude Code, Codex or Python cannot start, the app says why.

## 1.0.1 (2026-12-18)

- Models rebuild faster.
- Sliders move smoothly instead of in steps of 1.
- Open Recent is a normal submenu.
- When the Python check fails, the setup window shows why.
- New app icon.

## 1.0.0 (2026-11-04)

- First release.
