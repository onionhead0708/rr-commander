#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Raymond Chiu
#
# Writes crates/dc-ui/src/captions.rs from upstream actions:
#   scripts/command-captions.py ../doublecmd/src/fmain.lfm > crates/dc-ui/src/captions.rs
import re, sys
src = open(sys.argv[1], encoding='utf-8').read().split('\n')
def lfm_str(s):
    out=''; i=0
    while i < len(s):
        c=s[i]
        if c=="'":
            j=i+1
            while True:
                k=s.index("'",j)
                if k+1<len(s) and s[k+1]=="'": out+=s[j:k]+"'"; j=k+2; continue
                out+=s[j:k]; i=k+1; break
        elif c=='#':
            m=re.match(r'#(\d+)',s[i:]); out+=chr(int(m.group(1))); i+=len(m.group(0))
        else: i+=1
    return out
acts={}; cur=None; i=0
while i < len(src):
    line=src[i]
    m=re.match(r'\s*object act(\w+): TAction',line)
    if m: cur=m.group(1); acts[cur]={}; i+=1; continue
    if cur:
        m=re.match(r'\s*(Caption|Hint) = (.*)$',line)
        if m:
            val=m.group(2)
            while val.rstrip().endswith('+'):
                i+=1; val=val.rstrip()[:-1]+src[i].strip()
            if val.strip()=='':
                # multi-line string starts next line
                pass
            acts[cur][m.group(1)]=lfm_str(val)
        if re.match(r'\s*end\s*$',line): cur=None
    i+=1
def esc(s): return s.replace('\\','\\\\').replace('"','\\"').replace('\n','\\n').replace('\r','')
print("// SPDX-License-Identifier: GPL-3.0-or-later\n// Copyright (C) 2026 Raymond Chiu\n")
print("//! Command captions and hints, generated from upstream's actions\n//! (`doublecmd/src/fmain.lfm`, `TAction` `Caption`/`Hint`) by\n//! `scripts/command-captions.py`. Do not edit by hand.\n")
print("/// `(command, caption, hint)`, sorted by command; captions keep their\n/// `&` mnemonic markers.")
print("pub const CAPTIONS: &[(&str, &str, &str)] = &[")
for name in sorted(acts, key=lambda n: ('cm_'+n).lower()):
    a=acts[name]
    print(f'    ("cm_{name}", "{esc(a.get("Caption",""))}", "{esc(a.get("Hint",""))}"),')
print("];")
