def transform(word):
    acc = 7
    for ch in word:
        acc = (acc * 31 + ord(ch)) & 0xFFFFFF
    return acc
