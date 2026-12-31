FERRUM NAVIGATOR

A keyboard-driven file manager with two panels, for Windows 11 on x64
processors.


START

There is nothing to install. Unpack the ZIP file into a folder of your own,
for example D:\Tools\Ferrum, and start fn.exe. Administrator rights are not
needed. To remove the program, delete that folder and the settings (below).

The program is not signed, so Windows does not know who made it. At the first
start it may say "Windows protected your PC". Check the download first: in
PowerShell, in the folder with the ZIP file,

    (Get-FileHash .\fn-<version>-windows-x64.zip).Hash

must give the same letters and digits as the .sha256 file published beside it;
capital or small letters make no difference. If they differ, do not start the
program and download it again. If they are the same, the file arrived as it
was published, and "More info" and then "Run anyway" start it.

Where Smart App Control is on (Windows Security > App & browser control),
Windows can block programs without a signature and offers no "Run anyway".
On a PC managed by a company its rules can do the same.

SHA256SUMS.txt has the checksums of the single files.

SHORTCUTS.txt lists all keys, RELEASE-NOTES.txt what the program can and
cannot do.


WHERE THE SETTINGS ARE

    %APPDATA%\Ferrum Navigator\fn.ini

Or in the folder of the program, which makes it portable: choose that in
Options > Settings > General. The file fn.ini beside fn.exe is then used
instead, and the program keeps everything in its own folder. To begin that
way, make fn.ini there with these two lines before the first start:

    version=1
    end

Up to version 1.1 there was one file, settings.ini. The program takes it over
at the first start and keeps what is in it.

Beside fn.ini the program keeps

    fn-state.ini        What it remembers by itself: open tabs, the place of
                        the window, the widths of columns, names typed before
    fn-remote.ini       Your connections to servers, without passwords, and
                        the certificates you trusted
    fn.ini.bak and      The files before the last change
    the like
    sync\               What folders had in common when they were last
                        synchronized: names, sizes and dates
    jobs\               A record of each copy, move, pack, rename or
                        synchronization while it runs

Options > Settings has the common settings in a window: themes, font, icons,
the colors of file names, an external editor, the programs for RAR and more.
fn.ini is plain text and has everything else as well. Options > Edit fn.ini
opens it, and Options > Reload fn.ini applies the changes. A few things need
the program to be started again. The file has [Sections] to find things; they
are only for reading, a line works in any of them.

    key.copy=F5                 Shortcuts, see SHORTCUTS.txt
    color=#0000e0 #00ffff exe com
                                The color of names with these extensions, in
                                the Light theme and in Dark; * is for all
                                others. The last line with an extension counts.
    icons=generic               Or none, original, or programs: the original
                                ones for programs and shortcuts only
    light.... and dark....      The colors of the two themes
    hold_ms=500 and more        Times, sizes and limits. Above each one a line
                                says what it is and what it can be.
    list.... and icon....       Lists of extensions: programs, files that are
                                packed already, which icon a file has

Delete a line to have its standard value back.


NEW VERSIONS

The program looks for a new version only if you ask it to. Options >
Settings > General has a choice to do so once a day, Options > Look for updates
now does it at once. A newer version then shows in the menu bar; a click offers to
open its page in your browser. Nothing is downloaded or replaced by itself.
Replace fn.exe with the new one while the program is closed; the settings stay.

For this the program asks github.com for the name of the latest release. It
sends no version, no identification and nothing about you or your files; as
with any request GitHub sees your network address. To make sure that it never
goes to the network, leave the option off, or put update_check=0 in
fn.ini.


BACKUP

Close the program and copy fn.ini, fn-state.ini, fn-remote.ini and the folder
sync. To restore them, put them back while the program is closed. For the same
settings on another PC, fn.ini is enough, and fn-remote.ini for your connections.
Without the folder sync the next synchronization in both directions is like the
first one: nothing counts as deleted.


WHEN SOMETHING GOES WRONG

Settings. A damaged fn.ini is renamed to fn.ini.damaged, and the backup is
used; the same goes for fn-state.ini and fn-remote.ini. To start afresh,
close the program and delete these files and their backups.

A crash or power failure during a copy. The next start says what was being
done and how far it got. Nothing is continued or repeated by itself. Files are
written under a name like ~fn-....tmp and get their real name only when they
are complete, so a file with its real name is a whole one. The program offers
to delete an unfinished ~fn-....tmp file. A move deletes the source only after
the copy is complete.

An interrupted multi-rename. The next start offers to give the old names back.
Do not delete files named ~fn-....tmp before that: these are your own files
between two names.

Deleted files. F8 and synchronizing use the Recycle Bin. Shift+F8 does not.
Files that are replaced while copying or synchronizing do not go there either.


LICENSE

Ferrum Navigator is free software under the MIT license or the Apache License
2.0, as you prefer: LICENSE-MIT.txt, LICENSE-APACHE.txt. It comes without any
warranty. The THIRD-PARTY files have the licenses of what it is built from.
