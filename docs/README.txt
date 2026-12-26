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

    %APPDATA%\Ferrum Navigator\settings.ini

Or, if there is a file settings.ini beside fn.exe, that one is used instead,
and the program keeps everything in its own folder. To begin that way, make
settings.ini there with these two lines before the first start:

    version=1
    end

Beside settings.ini the program keeps

    settings.ini.bak    The settings before the last change
    sync\               What folders had in common when they were last
                        synchronized: names, sizes and dates
    jobs\               A record of each copy, move, pack, rename or
                        synchronization while it runs

settings.ini is plain text. Options > Edit settings file opens it, and
Options > Reload settings applies the changes. Some lines can only be set
there:

    editor="C:\Program Files\Editor\editor.exe" "%1"
                                The editor for F4; empty is Notepad
    winrar=C:\Program Files\WinRAR
                                Needed to unpack and to make RAR archives
    compare_seconds=2           Dates this far apart count as the same
    unpack_ask_gb=10            Unpacking more than this asks first
    unpack_ask_files=100000
    font=IBM Plex Mono 11       The font of the file lists and its size; empty
                                is Consolas 10
    programs_first=1            Files that can be run right after the folders;
                                also in the View menu
    full_names=1                Extensions next to the names; also in the View
                                menu
    fit_columns=1               Columns as wide as what is in them; also in the
                                View menu
    folder_brackets=1           Folders as [name]; also in the View menu
    color=#c04040 exe bat cmd   The color of names with these extensions, in
                                place of the one of their type
    key.copy=F5                 Shortcuts, see SHORTCUTS.txt


NEW VERSIONS

The program looks for a new version only if you ask it to. Options > Look for
updates at start does so once a day, Options > Look for updates now at once. A
newer version then shows in the menu bar; a click offers to open its page in
your browser. Nothing is downloaded or replaced by itself. Replace fn.exe with
the new one while the program is closed; the settings stay.

For this the program asks github.com for the name of the latest release. It
sends no version, no identification and nothing about you or your files; as
with any request GitHub sees your network address. To make sure that it never
goes to the network, leave the option off, or put update_check=0 in
settings.ini.


BACKUP

Close the program and copy settings.ini and the folder sync. To restore them,
put them back while the program is closed. Without the folder sync the next
synchronization in both directions is like the first one: nothing counts as
deleted.


WHEN SOMETHING GOES WRONG

Settings. A damaged settings.ini is renamed to settings.ini.damaged, and the
backup is used. To start afresh, close the program and delete settings.ini and
settings.ini.bak.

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
