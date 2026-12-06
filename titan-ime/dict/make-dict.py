#!/usr/bin/python3
"""Make titan-ime's word lists: words.tsv (word, weight) and bigrams.tsv (word, next word,
count), from Debian's word lists and presage's English n-grams.

  make-dict.py DEBS_DIR OUT_DIR

DEBS_DIR holds the unpacked packages wamerican-small, wamerican, wamerican-large (SCOWL sizes
35, 50, 70: the smaller the list a word is in, the more common it is) and libpresage-data
(database_en.db: word and word-pair counts from public-domain books). A word's weight is its
presage count if it has one, else its SCOWL tier's; titan-ime adds what the user types to it."""
import os, sqlite3, sys

src, out = sys.argv[1], sys.argv[2]
d = os.path.join(src, "usr/share/dict")
TIERS = [("american-english-small", 300), ("american-english", 60), ("american-english-large", 8)]
# contractions the lists skip or presage splits ("don t")
CONTRACTIONS = {"don't": 9000, "it's": 8000, "I'm": 9000, "can't": 6000, "didn't": 5000, "I'll": 4000,
                "won't": 3000, "isn't": 3000, "that's": 5000, "doesn't": 3000, "I've": 3000, "you're": 3000,
                "there's": 2500, "let's": 2500, "he's": 2500, "she's": 2500, "we're": 2500, "they're": 2500,
                "what's": 2000, "wasn't": 2000, "couldn't": 1500, "wouldn't": 1500, "shouldn't": 1000,
                "I'd": 1500, "you'll": 1500, "you've": 1200, "aren't": 1200, "haven't": 1500, "we'll": 1200}

weight = {}
for name, w in TIERS:
    for line in open(os.path.join(d, name), encoding="utf-8"):
        word = line.strip()
        if not word or word.endswith("'s") or not all(c.isalpha() or c in "'-" for c in word):
            continue
        weight.setdefault(word, w)

db = sqlite3.connect(os.path.join(src, "usr/share/presage/database_en.db"))
counts = dict(db.execute("select word, count from _1_gram"))
for word in list(weight):
    c = counts.get(word.lower())
    if c and word == word.lower():
        weight[word] = 1000 + c * 50
for word, w in CONTRACTIONS.items():
    weight[word] = w * 10
# "i" as a word is "I"
weight["I"] = 1000 + counts.get("i", 0) * 50
weight.pop("i", None)

os.makedirs(out, exist_ok=True)
with open(os.path.join(out, "words.tsv"), "w", encoding="utf-8") as f:
    for word in sorted(weight, key=lambda w: (w.lower(), w)):
        f.write("%s\t%d\n" % (word, weight[word]))

known = {w.lower() for w in weight}
follow = {}
for w1, w2, c in db.execute("select word_1, word, count from _2_gram where count >= 2 order by count desc"):
    if not (w1.isalpha() and w2.isalpha()) or (len(w2) == 1 and w2 not in "ai") or (len(w1) == 1 and w1 not in "ai"):
        continue
    if w1 not in known or w2 not in known:
        continue
    l = follow.setdefault(w1, [])
    if len(l) < 6:
        l.append((w2 if w2 != "i" else "I", c))
with open(os.path.join(out, "bigrams.tsv"), "w", encoding="utf-8") as f:
    for w1 in sorted(follow):
        for w2, c in follow[w1]:
            f.write("%s\t%s\t%d\n" % (w1, w2, c))
print("%d words, %d bigrams" % (len(weight), sum(len(v) for v in follow.values())))
