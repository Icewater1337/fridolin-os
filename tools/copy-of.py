# copy-of.py CHECKOUT COMMIT FOLDER: what a repository has committed, as a folder of
# our own to build from. The checkout is only read. FOLDER/version says what it is,
# and stays as it is while nothing changed.
import os, subprocess, sys
checkout, at, folder = sys.argv[1:]
git = lambda *a: subprocess.run(["git", "-C", checkout, *a], check=True, stdout=subprocess.PIPE).stdout
commit = git("rev-parse", at).decode().strip(); name = git("describe", "--tags", "--always", commit).decode(); note = os.path.join(folder, "version")
if not (os.path.exists(note) and open(note).read() == name):
    os.makedirs(folder, exist_ok=True)
    subprocess.run(["tar", "-x", "-C", folder], input=git("archive", commit), check=True)
    open(note, "w").write(name)
