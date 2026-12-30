"""Reading a hook's event and answering it."""
import json
import sys


def read_event():
    return json.load(sys.stdin)


def answer(**fields):
    """Prints the answer; fields that are None or empty text are left out,
    and with none left nothing is printed ("no opinion")."""
    fields = {key: value for key, value in fields.items() if value not in (None, "")}
    if fields:
        print(json.dumps(fields))


def deny(reason):
    answer(decision="deny", reason=reason)


def hold(reason):
    """pre_stop: the turn goes on, twice at most."""
    answer(decision="hold", reason=reason)


def rewrite(tool_input):
    answer(decision="rewrite", input=tool_input)
