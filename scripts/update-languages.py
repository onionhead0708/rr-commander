#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Writes crates/dc-ui/assets/language/*.po from upstream's translations:
#   scripts/update-languages.py ../doublecmd/language
# Only texts that dblcmdr's sources use are kept. Run it again after adding
# texts or updating upstream; `--missing` lists what upstream does not have.
import collections, glob, os, re, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = f'{ROOT}/crates/dc-ui/src'
OUT = f'{ROOT}/crates/dc-ui/assets/language'

# Looks like a text of upstream's that means something else.
# The last ones are names of operations, whose "3 items" is English.
OTHERS = {'to', 'Line', 'Delete {}', 'Wipe {}'}

# Our wording: upstream's for the same thing; with a number, that item of a
# list "a;b;c". `#` and a key where the same English has several meanings.
ALIASES = {
    # Find Files
    'Search in': 'Start in &directory',
    'Subfolders': 'Search su&bdirectories:',
    'Find text': 'Find &text in file',
    'Not containing': 'Find files N&OT containing the text',
    'File masks': '&File mask',
    'Partial name': 'Searc&h for part of file name',
    'Whole words': '&Whole words only',
    'Feed to panel': 'Feed to &listbox',
    'All (unlimited)': 'all (unlimited depth)',
    'Current folder only': 'current dir only',
    'name': 'same name',
    'size': 'same size',
    'content': 'same content',
    'hash': 'same hash',
    'Encodings': 'Encodin&g:',
    'seconds': 'Second(s)',
    'minutes': 'Minute(s)',
    'hours': 'Hour(s)',
    'days': 'Day(s)',
    'weeks': 'Week(s)',
    'months': 'Month(s)',
    'years': 'Year(s)',
    # Main window
    'Exit': 'E&xit',
    'New folder': 'Create &Directory',
    'Home folder': 'Go to home directory',
    'Root folder': 'Go to root directory',
    'Parent folder': 'Go to parent directory',
    "Right panel shows the left one's folder":
        'Show current directory of the left panel in the right panel',
    "Left panel shows the right one's folder":
        'Show current directory of the right panel in the left panel',
    'Folder': 'Directory',
    # Operations
    # Without the name.
    'Copy {} to:': '#ulng.rsdlgcp',
    'Move/rename {} to:': '#ulng.rsdlgmv',
    'Pack "{}" to the archive:': 'Pack file(s) to the file:',
    'Pack {} items to the archive:': 'Pack file(s) to the file:',
    'Extract "{}" to:': 'Unpack files',
    'Extract {} archives to:': 'Unpack files',
    'Move "{}" to the trash?': 'Delete selected "%s" into trash can?',
    'Move {} items to the trash?': 'Delete %d selected files/directories into trash can?',
    'Delete "{}"?': 'Delete selected "%s"?',
    'Delete {} items?': 'Delete %d selected files/directories?',
    'Cannot copy or move a file onto itself: {}': 'You can not copy/move a file "%s" to itself!',
    '{} is read-only or hidden. Delete it?':
        'File %s is marked as read-only/hidden/system. Delete it?',
    'Cannot overwrite folder {} with a file':
        'There already exists a directory named "%s".',
    'Encrypt (asks for a password)': '#tfrmpackdlg.cbencrypt.caption',
    # Options
    'Viewer': '#ulng.rstoolviewer',
    'Editor': '#ulng.rstooleditor',
    'Keyboard': '#ulng.rsoptionseditorkeyboard',
    'File operations': '#ulng.rsoptionseditorfileoperations',
    'Others': 'Other',
    'Use an external viewer (F3)': '&Use external program',
    'Use an external editor (F4)': '&Use external program',
    'Use an external differ': '&Use external program',
    'Buffer size for file operations (KiB):': '&Buffer size for file operations (in KB):',
    'Show a confirmation window for:': 'Show confirmation window for:',
    'Show the copy/move dialog after a drop': '&Show confirmation dialog after drop',
    'Show a tooltip for files in the panels': '&Show tooltip for files in the file panel',
    'Process comments with files and folders (descript.ion)':
        '&Process comments with files/folders',
    'Show the progress of operations at first in:': 'Show operations progress &initially in',
    'Skip errors of file operations without asking':
        'S&kip file operations errors and write them to log window',
    'Command for just running a terminal (F9):': 'Command for just running terminal:',
    'Command for running a command in a terminal and closing it afterwards:':
        'Command for running a command in terminal and close after:',
    'Command for running a command in a terminal that stays open:':
        'Command for running a command in terminal and stay open:',
    'Keep the terminal open afterwards': '&Keep terminal window open after executing program',
    'Show the active folder in the window title':
        'Show &current directory in the main window title bar',
    'Show the tab row also when there is only one tab':
        '&Show tab header also when there is only one tab',
    'Open new tabs next to the current tab (else at the end)': 'Open &new tabs near current tab',
    'A double click on a tab:': 'Action to do when double click on a tab:',
    'Function key buttons': 'Show function &key buttons',
    'Status line': 'Show &status bar',
    "Don't show the files and folders below":
        "&Ignore (don't show) the following files and folders:",
    "Keep made thumbnails in the desktop's thumbnail cache": '&Save thumbnails in cache',
    'Hide these drives (masks, separated by ;)': 'Drives &blacklist',
    'Choose': 'Select',
    'Settings file': 'Configuration file:',
    # Hotlist, favorite tabs
    'At the beginning': ('Add at beginning;Add at the end;Alphabetical sort', 0),
    'At the end': ('Add at beginning;Add at the end;Alphabetical sort', 1),
    'Alphabetical order': ('Add at beginning;Add at the end;Alphabetical sort', 2),
    'Save the directory history': 'Save dir history:',
    'Keep existing tabs': 'Existing tabs to keep:',
    'Saved left tabs go': 'Tabs saved on left will be restored to:',
    'Saved right tabs go': 'Tabs saved on right will be restored to:',
    # Multi-rename
    'First match only': 'Replace only once per file',
    'Also in the extension': 'Replace also in file extensions',
    'Old name': 'Old File Name',
    'New preset name': 'Enter new preset name',
    'Delete preset "{name}"?': 'Are you sure you want to delete preset "%s"?',
    # Questions
    'There is not enough free space. Copy it anyway?':
        'No enough free space on target drive, Continue?',
    'Overwrite smaller': 'Overwrite All S&maller',
    'Overwrite larger': 'Overwrite All &Larger',
    'Auto-rename': 'A&uto-rename source files',
    'Rename existing': 'Auto-rename tar&get files',
    'asking': 'Waiting for user response',
    'Folder {} exists. Merge into it?': 'Folder %s exists, merge?',
    'File not found: {}': 'File "%s" not found.',
    'Cannot copy the special file {}': 'Cannot copy special file %s',
    'The passwords differ. ': 'Passwords are different!',
}

# Names of languages that upstream's files leave out or misspell.
NAMES = {
    'bg': 'Български', 'cs': 'Čeština', 'el': 'Ελληνικά', 'fr': 'Français',
    'he': 'עברית', 'hr': 'Hrvatski', 'nb': 'Norsk bokmål', 'nn': 'Norsk nynorsk',
    'pl': 'Polski', 'sr': 'Српски', 'sr@latin': 'Srpski', 'tr': 'Türkçe',
    'uk': 'Українська',
}


def unquote(text):
    return re.sub(r'\\(.)', lambda m: {'n': '\n', 't': '\t', 'r': '\r'}.get(m[1], m[1]), text)


def quote(text):
    return text.replace('\\', '\\\\').replace('"', '\\"').replace('\n', '\\n').replace('\r', '')


def read_po(path):
    """[(key, English, translation)] and the header."""
    entries, entry, field = [], {}, None

    def done():
        if 'msgid' in entry and not entry.get('fuzzy'):
            entries.append((entry.get('key', ''), unquote(entry['msgid']), unquote(entry.get('msgstr', ''))))

    for line in open(path, encoding='utf-8'):
        line = line.rstrip('\n')
        if not line.strip():
            done()
            entry, field = {}, None
        elif line.startswith('#: '):
            entry['key'] = line[3:].strip().lower()
        elif line.startswith('#,') and 'fuzzy' in line:
            entry['fuzzy'] = True
        elif m := re.match(r'(msgid|msgstr|msgctxt) "(.*)"$', line):
            field = m[1]
            entry[field] = m[2]
        elif field and (m := re.match(r'"(.*)"$', line)):
            entry[field] += m[1]
    done()
    header = next((t for k, e, t in entries if e == ''), '')
    return [e for e in entries if e[1]], header


END = re.compile(r'\s*(\.\.\.|…|:|：)\s*$')


def bare(text):
    """Without mnemonic letters."""
    # Chinese, Japanese and Korean have them behind: 取消(&C)
    text = re.sub(r'\s*\(&\w\)', '', text)
    return re.sub(r'&(.)', r'\1', text)


HOLE = re.compile(r'%[sdu]|\{\w*\}')


def norm(text):
    return END.sub('', HOLE.sub('{}', bare(text))).strip().lower()


def fit(ours, theirs, text):
    """`text`, the translation of `theirs`, for our wording: mnemonics,
    colons and dots only where ours has them."""
    if not re.search(r'&\w', ours):
        text = bare(text)
    # Holes are filled in order (`i18n::fill`).
    if holes(text) != holes(theirs) or re.search(r'%\d+:', text):
        return ''
    text = re.sub(r'%[sdu]', '{}', text).replace('%%', '%')
    ending = END.search(ours)
    if not ending:
        if END.search(theirs):
            text = END.sub('', text)
    elif not END.search(text):
        text += ending[0]
    return text.strip() if ours == ours.strip() else text


def holes(text):
    return len(HOLE.findall(text))


# A key in a label: `F5 Copy`, `Cancel (Esc)`.
KEY = r'(?:(?:Ctrl|Alt|Shift)\+)*(?:F\d+|Esc|Enter|Ins|Del|[A-Z]|[↑↓←→])'
KEYED = re.compile(rf'({KEY} |)(.*?)(\s*\({KEY}\)|)$', re.S)


def literals():
    """What our sources say to the user, more or less: extra ones do no
    harm."""
    found = set()
    for path in sorted(glob.glob(f'{SRC}/**/*.rs', recursive=True)):
        if os.path.basename(path) in ('captions.rs', 'keymap.rs', 'actions.rs'):
            continue
        source = open(path, encoding='utf-8').read().split('#[cfg(test)]\nmod tests')[0]
        source = re.sub(r'^\s*//.*$', '', source, flags=re.M)
        # A line that goes on in the next one.
        source = re.sub(r'\\\n\s*', '', source)
        for text in re.findall(r'"((?:[^"\\\n]|\\.)*)"', source):
            text = unquote(text)
            if text in ALIASES or re.search(r'[A-Za-z]{2}', text) and re.match(r'[A-Z&]', text):
                found.add(text)
        found.update(map(unquote, re.findall(r'\btrf?!?\(\s*"((?:[^"\\\n]|\\.)*)"', source)))
    return sorted(found)


def captions():
    """(command, caption, hint) of captions.rs."""
    source = open(f'{SRC}/captions.rs', encoding='utf-8').read()
    string = r'"((?:[^"\\]|\\.)*)"'
    return [
        tuple(map(unquote, m))
        for m in re.findall(rf'\(\s*{string},\s*{string},\s*{string},?\s*\)', source)
    ]


def main():
    missing = '--missing' in sys.argv
    source = next(a for a in sys.argv[1:] if not a.startswith('--'))
    texts, commands = literals(), captions()
    os.makedirs(OUT, exist_ok=True)
    template, _ = read_po(f'{source}/doublecmd.pot')
    exact, loose = collections.defaultdict(list), collections.defaultdict(list)
    for key, english, _ in template:
        exact[english].append((key, english))
        exact['#' + key].append((key, english))
        loose[norm(english)].append((key, english))
    # Where to look for each of our texts.
    places, keyed = {}, {}
    for text in sorted(ALIASES.keys() - set(texts) - {KEYED.match(t)[2] for t in texts}):
        print(f'alias not used: {text!r}', file=sys.stderr)
    for text in set(texts) - OTHERS:
        wanted, item = ALIASES.get(text, text), None
        if isinstance(wanted, tuple):
            wanted, item = wanted
        found = exact.get(wanted) or loose.get(norm(wanted), [])
        before, middle, after = KEYED.match(text).groups()
        if not found and middle and (before or after):
            wanted = ALIASES.get(middle, middle)
            found = [(k, e, None) for k, e in exact.get(wanted) or loose.get(norm(wanted), [])]
            if found:
                keyed[text] = (before, middle, after)
                places[text] = found
            continue
        # Only an alias may leave out what our text names.
        most = holes(text)
        found = [
            (k, e, item) for k, e in found if holes(e) == most or text in ALIASES and holes(e) < most
        ]
        if found:
            places[text] = found
        elif text in ALIASES:
            sys.exit(f'alias not found: {text!r} -> {wanted!r}')
    if missing:
        print('\n'.join(t for t in texts if t not in places))
        return
    for path in sorted(glob.glob(f'{source}/doublecmd.*.po')):
        code = os.path.basename(path).split('.')[1]
        entries, header = read_po(path)
        by_key = {k: (e, t) for k, e, t in entries if t}
        name = re.search(r'X-Native-Language: *(.*)', header)
        out = []
        for command, caption, hint in commands:
            for what, text in (('caption', caption), ('hint', hint)):
                english, translated = by_key.get(f'tfrmmain.act{command[3:]}.{what}'.lower(), ('', ''))
                if text and translated and norm(english) == norm(text) and translated != text:
                    out.append((command + '.' + what, text, translated.replace('\r', '')))
        for text, found in sorted(places.items()):
            votes = collections.Counter()
            for key, english, item in found:
                now, translated = by_key.get(key, ('', ''))
                if not translated or now != english:
                    continue
                if item is not None:
                    items = translated.split(';')
                    if len(items) != len(english.split(';')):
                        continue
                    english, translated = english.split(';')[item], items[item]
                before, ours, after = keyed.get(text, ('', text, ''))
                if fitting := fit(ours, english, translated):
                    votes[before + fitting + after] += 1
            if votes and votes.most_common(1)[0][0] != text:
                out.append(('', text, votes.most_common(1)[0][0]))
        with open(f'{OUT}/{code}.po', 'w', encoding='utf-8') as file:
            file.write(
                '# Made from Double Commander\'s translation by scripts/update-languages.py.\n'
                '# Copyright (C) its translators; GPL-2.0-or-later. Do not edit by hand.\n'
                'msgid ""\nmsgstr ""\n'
                f'"Language: {code}\\n"\n'
                '"Content-Type: text/plain; charset=UTF-8\\n"\n'
                f'"X-Native-Language: {quote(NAMES.get(code) or name[1].strip())}\\n"\n'
            )
            for context, english, translated in out:
                file.write('\n')
                if context:
                    file.write(f'msgctxt "{context}"\n')
                file.write(f'msgid "{quote(english)}"\nmsgstr "{quote(translated)}"\n')
        print(f'{code}: {len(out)}', end='  ')
    print(f'\n{len(places)} of {len(texts)} texts, {len(commands)} commands')


main()
