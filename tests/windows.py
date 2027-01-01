#!/usr/bin/env python3
"""A real Windows, installed without anybody and then asked from the inside.

    windows.py ISO FOLDER [part ...]     on a Mac or Linux, with what make has built
    windows.py inside PART ...           the same in the system

The parts, each a start of our system with the same disk: "install" from the ISO, "use":
network, clock, disk, devices, how much it takes at rest, off and on again, "plug": both
are switched off in the middle of work, "back": they come back by themselves; and only when
asked for "usb": its devices come and go, "idle": they fall asleep, "button": how it
switches itself off, "locked": and when nobody is there, "off" and "after": it is locked and this
whole system goes off, and it is there again, "pulls": its plug is pulled over
and over, "starts": it is started so. The ISO is Microsoft's trial; it is never part of
anything that is given away. FOLDER gets pictures of the screen."""
import base64, hashlib, http.server, os, re, socket, subprocess, sys, threading, time, zlib

HERE = os.path.dirname(os.path.abspath(__file__))
ROOM = 48 << 30
MUCH = 200_000_000


class Much(http.server.BaseHTTPRequestHandler):
    """Something in the local network, as far as the system can see: 200 MB."""

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", str(MUCH))
        self.end_headers()
        for _ in range(MUCH // 1_000_000):
            self.wfile.write(bytes(1_000_000))

    def log_message(self, *a):
        pass


def host(iso, folder, parts):
    os.makedirs(folder, exist_ok=True)
    for port in 18998, 18999:
        s = http.server.ThreadingHTTPServer(("127.0.0.1", port), Much)
        threading.Thread(target=s.serve_forever, daemon=True).start()
    disk = f"{folder}/data.disk"
    if not os.path.exists(disk):
        with open(disk, "wb") as f:
            f.truncate(ROOM + (8 << 30))
    memory, cpus = os.environ.get("MEM", "8"), os.environ.get("CPUS", "4")
    result = 0
    for part in parts:
        minutes = int(os.environ.get("MINUTES", {"install": 190, "use": 150, "usb": 120, "idle": 120, "button": 200, "locked": 200, "off": 90, "after": 90, "pulls": 290, "starts": 290, "plug": 170, "back": 90}[part]))
        # With a network it loads its updates before anybody can use it. That takes an hour here.
        net = "user,restrict=on" if part == "install" and os.environ.get("ALONE") else "user"
        kept = "SERVICE=" + base64.b64encode(open("image/system/etc/system/services/pc", "rb").read()).decode() if part in ("off", "after") else ""
        cmd = ["out/vm", "-arch", "amd64", "-machines", "-mem", f"{int(memory) + 3}G", "-cpus", os.environ.get("ALL", cpus), "-net", net, "-up", "-time", str(60 * minutes),
               "-disk", disk, "-disk", iso, "-job", f"LOOK={os.environ.get('LOOK', '')} START_MINUTES={os.environ.get('START_MINUTES', 200)} ENDS={os.environ.get('ENDS', '')} {kept} python3 /tests/windows.py inside {part} {memory} {cpus} {minutes}"]
        p = subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True, errors="replace")
        good, passed = False, 0
        with open(f"{folder}/{part}.log", "w") as log:
            for l in p.stdout:
                if m := re.search(r"PICTURE (\S+) (\S+)", l):
                    try:
                        open(f"{folder}/{m[1]}.png", "wb").write(base64.b64decode(m[2]))
                    except ValueError:
                        pass  # torn: another line came in between
                    continue
                print(l, end="", flush=True)
                log.write(l)
                log.flush()
                if f"WINDOWS PASS {part}" in l:
                    good, passed = True, time.time()
            code = p.wait()
            l = f"after that our system needed {time.time() - passed:.0f} s to go off\n" if good else ""
            print(l, end="", flush=True)
            log.write(l)
        fine = good and code in ((0, 124, 125, 137) if part == "plug" else (0,))
        if not fine:
            print(f"WINDOWS FAIL {part} ({code})", flush=True)
            result = result or code or 1
            if part == "install":
                break
    sys.exit(result)


# ---- in the system ----
start = time.time()
seen = None


def say(*a):
    print(f"[{time.time() - start:6.0f}]", *a, flush=True)


def pc(*a, **k):
    return subprocess.run(["pc", *a], capture_output=True, text=True, **k)


def picture(name, always=True):
    global seen
    p = subprocess.run(["pc", "picture", "win"], capture_output=True)
    h = hashlib.sha256(p.stdout).digest()
    if p.returncode == 0 and (always or h != seen):
        seen = h
        print(f"\nPICTURE {name} {base64.b64encode(p.stdout).decode()}", flush=True)


def once(code, limit):
    with socket.create_connection(("127.0.0.1", 8000), 5) as s:
        s.settimeout(limit)
        s.sendall(base64.b64encode(("$ProgressPreference='SilentlyContinue';" + code + "; 'over.'").encode()) + b"\n")
        b = b""
        while d := s.recv(65536):
            b += d
    said = b.decode(errors="replace").strip()
    if not said.endswith("over.") and not said.startswith("ERROR"):
        raise OSError("no whole answer")
    return said.removesuffix("over.").strip()


def ask(code, limit=300):
    """The same, but Windows may have more important things to do: on its first day it
    updates itself, and that has kept both processors busy for a quarter of an hour."""
    end = time.time() + 1800
    while True:
        try:
            return once(code, limit)
        except OSError as e:
            if time.time() > end:
                raise
            say("no answer yet:", e)
            time.sleep(10)


def explain():
    """what its processors are at, and what they ask for"""
    for _ in range(2):
        os.system("pkill -USR1 pc-machine")
        time.sleep(5.5)
    print(pc("log", "win").stdout[-40000:], flush=True)


def write(line):
    keys = {" ": "space", ".": "period", "-": "minus", "/": "slash", ":": "shift+semicolon", "&": "shift+7", "\\": "backslash", "|": "shift+backslash", "=": "equal"}
    if p := pc("type", "win", *[keys.get(c, c) for c in line], "enter").stderr:
        say("typing:", p)


def go_on():
    """Two pages of 26H2 wait for somebody on the way through its updates. "Something went wrong"
    hears the key, "Why did my PC restart?" only the mouse: at "Try again", and at "Next"."""
    pc("type", "win", "enter")
    time.sleep(5)
    pc("type", "win", "point:26930,27360", "point:26300,28670")


def helper():
    """On its way through the updates 26H2 leaves out our helper now and then, or forgets that it
    has to start it. So a person's hands do it once more, as an administrator."""
    say("the helper once more")
    pc("type", "win", "win+r")  # no "esc" before: should it start just now, that opens the firmware's setup
    time.sleep(10)
    pc("type", "win", "c", "m", "d", "ctrl+shift+enter")
    time.sleep(30)
    pc("type", "win", "alt+y")
    time.sleep(20)
    write("c:\\windows\\setup\\scripts\\setupcomplete.cmd & exit")
    time.sleep(60)
    picture("helper")


def inside():
    """the same from the desktop, about what should answer us"""
    pc("type", "win", "win+r")
    time.sleep(10)
    write("cmd")
    time.sleep(60)
    write("dir c:\\agent.ps1 c:\\windows\\setup\\scripts & schtasks /query /tn agent & netstat -an | findstr 8000 & ipconfig & ping -n 2 10.77.0.1")
    time.sleep(40)
    picture("inside")
    # Does its firewall keep us out, which was off once?
    write("cls & netsh advfirewall show allprofiles state & netsh advfirewall firewall show rule name=agent & tasklist | findstr powershell & curl -m 5 http://127.0.0.1:8000")
    time.sleep(30)
    picture("firewall")
    try:
        say("asked once more:", once("'here'", 60))
    except OSError as e:
        say("asked once more:", e)


def licence():
    """On a desktop where our helper is not, as Windows left out that step of the answers now and
    then: does it reach Microsoft, and what does its trial say?"""
    pc("type", "win", "win+r")
    time.sleep(10)
    write("cmd")
    time.sleep(40)
    write("curl -sm 20 http://www.msftconnecttest.com/connecttest.txt & curl -sm 20 https://activation-v2.sls.microsoft.com & cscript //nologo c:\\windows\\system32\\slmgr.vbs /dli")
    time.sleep(60)
    picture("licence")
    write("exit")


def trips():
    """how often its processors have come out so far, and why"""
    os.system("pkill -USR1 pc-machine")
    time.sleep(6)
    os.system("pkill -USR1 pc-machine")
    n = {}
    for l in [l for l in pc("log", "win").stdout.split("\n") if "out for:" in l][-int(os.environ.get("NCPU", 2)):]:
        for k, v in re.findall(r"(\w[\w ]*?) (\d+)", l.split("out for:")[1]):
            n[k] = n.get(k, 0) + int(v)
    return n


def network():
    """a window for commands, which Windows opens in its setup too, and what the network says there"""
    pc("type", "win", "shift+f10")
    time.sleep(40)
    pc("type", "win", "alt+tab")
    time.sleep(3)
    line = "ipconfig /all & ping -n 2 10.77.0.1 & curl -m 20 http://www.msftconnecttest.com/connecttest.txt & curl -sim 20 https://www.microsoft.com/robots.txt"
    write(line)
    time.sleep(50)
    picture("network")


def wait(minutes, what):
    begin = moved = shown = told = asked = time.time()
    stuck, why, help = 0, "", begin + (6000 if what == "installed" else 900)
    while time.time() < begin + 60 * minutes:
        tried = time.time()
        try:
            if once("'here'", 30) == "here":
                say(what, "after", round(time.time() - begin), "s")
                # We switch it off, and later nobody could get in now and then.
                say("its firewall:", ask("(Get-NetFirewallProfile | % { $_.Name + ' ' + $_.Enabled }) -join ', '"))
                return
        except OSError as e:
            why = f"{e}, after {time.time() - tried:.0f} s"
        now, before = time.time(), seen
        if now - shown > 15:
            shown = now
            picture(f"{what.split()[0]}-{int(now - start):05d}", always=False)
            if seen != before:
                moved = now
            elif now - moved > 120:
                say("nothing moves")
                stuck += 1
                if now - begin > 5000 and stuck % 3:
                    # "Something went wrong" while it loads updates: "Try again" waits for this key.
                    go_on()
                    moved = now
                    continue
                explain()
                network()
                write("exit")
                if now - begin > 5000:
                    licence()
                moved = now + 400
        if now > help:
            help = now + 900
            helper()
        if os.environ.get("LOOK") and now - asked > 170:
            asked = now
            explain()
        if now - told > 60:
            told = now
            say(pc("ls").stdout.strip(), "|", why)
        if " on " not in pc("ls").stdout:
            print(pc("log", "win").stdout[-3000:])
            sys.exit("WINDOWS FAIL it is off")
        if "gave up" in pc("log", "win").stdout:
            picture("gave-up")
            explain()
            sys.exit("WINDOWS FAIL it gave up")
        time.sleep(5)
    picture("late")
    inside()
    explain()
    sys.exit(f"WINDOWS FAIL {what}: too late")


bad = []


def check(name, good, *more):
    say("good " if good else "BAD  ", name, *more)
    if not good:
        bad.append(name)


def used():
    """seconds of processor time that the machine has taken"""
    n = subprocess.run("pgrep -o pc-machine", shell=True, capture_output=True, text=True).stdout.strip()
    f = open(f"/proc/{n}/stat").read().rsplit(")", 1)[1].split()
    return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")


def service():
    os.makedirs("/data/pc/files", mode=0o700, exist_ok=True)
    if not os.path.lexists("/data/pc/files/win.iso"):
        os.symlink("/dev/vdb", "/data/pc/files/win.iso")
    subprocess.Popen(["/usr/lib/fridolin-os/pcs"], stdout=open("/tmp/pcs.log", "a"), stderr=subprocess.STDOUT)
    for _ in range(100):
        if pc("ls").returncode == 0:
            return
        time.sleep(0.1)
    sys.exit("WINDOWS FAIL no service: " + open("/tmp/pcs.log").read())


def whole():
    """The service as the whole system has it, kept by the first program. Only that waits for it
    when the system goes off."""
    if "\npc:" not in open("/etc/passwd").read():
        open("/etc/passwd", "a").write("pc:x:10003:10003::/data/pc:/bin/false\n")
    subprocess.run("chown -R 10003:10003 /data/pc", shell=True, check=True)
    os.makedirs("/data/system/services", exist_ok=True)
    open("/data/system/services/pc", "wb").write(base64.b64decode(os.environ["SERVICE"]))
    subprocess.run(["sys", "load"], check=True)
    for _ in range(600):
        if pc("ls").returncode == 0:
            return
        time.sleep(0.2)
    sys.exit("WINDOWS FAIL no service")


def install(memory, cpus, minutes):
    answers = open(f"{HERE}/windows/answers.xml").read()
    answers = answers.replace("@AGENT@", base64.b64encode(open(f"{HERE}/windows/agent.ps1", "rb").read()).decode())
    answers = answers.replace("@DONE@", base64.b64encode(open(f"{HERE}/windows/done.cmd", "rb").read().replace(b"\n", b"\r\n")).decode())
    p = pc("new", "win", "--disk", f"{ROOM >> 30}G", "--memory", f"{memory}G", "--cpus", str(cpus), "--installer", "win.iso",
           "--publish", "8000:8000", "--allow", "10.0.2.2:18999", "--answers", answers)
    say(p.stdout + p.stderr)
    say(subprocess.run("df -h /data/pc", shell=True, capture_output=True, text=True).stdout)
    p = pc("start", "win")
    say(p.stdout + p.stderr)
    wait(minutes - 25, "installed")
    logged_on()
    say(ask("[Environment]::OSVersion.VersionString; (Get-CimInstance Win32_OperatingSystem).Caption"))
    picture("desktop")
    stop()


def logged_on():
    """The desktop is there, and the first minutes with it are over. Before that comes what
    Windows does before anybody may use it; that can take longer than the installation."""
    end, moved = time.time() + 3600, time.time()
    for i in range(1000):
        if time.time() > end:
            break
        # Behind them may be a restart of its own. Who switches it off before that comes back to them.
        on = ask("$s = Get-ItemProperty HKLM:\\SYSTEM\\Setup; '' + $s.OOBEInProgress + $s.SystemSetupInProgress + ' ' + "
                 "(Get-ItemProperty HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Setup\\State).ImageState")
        if "1" in on and time.time() < end - 1800:
            say("its setup goes on:", on)
            picture(f"setup-{i:03d}", always=False)
            time.sleep(60)
            if i % 3 == 2:
                go_on()
            continue
        # The usual version has its pages in front of a desktop that is there already.
        if ask("[bool](Get-Process explorer -ErrorAction 0)") == "True" and notepad(10):
            say("the desktop", on)
            beats = "[Diagnostics.Stopwatch]::GetTimestamp()"  # since its start
            there = int(ask(beats))
            restarts()
            try:
                why()
            except OSError as e:
                say("no answer why:", e)
            time.sleep(60)
            if int(ask(beats)) > there:
                return
            say("it has restarted once more, by itself")  # and may have its pages again
            continue
        before = seen
        picture(f"logon-{i:03d}", always=False)
        if seen != before:
            moved = time.time()
        elif time.time() - moved > 90:
            # "Why did my PC restart?", "Something went wrong": the button that goes on waits for this.
            say("a page that waits for somebody")
            go_on()
            moved = time.time()
        if i % 30 == 29:
            restarts()
        time.sleep(10)
    restarts()
    explain()
    sys.exit("WINDOWS FAIL no desktop")


def restarts():
    """Who wanted them: 1074 a program, 41 and 6008 nobody, 1001 it gave up."""
    say(ask("Get-WinEvent -FilterHashtable @{LogName='System'; Id=12, 13, 41, 109, 1001, 1074, 6008} -ErrorAction 0 | select -First 25 | "
            "% { $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.Id + ' ' + ($_.Message -replace '\\s+', ' ') }"))


def why():
    """What one of Windows' own tasks restarted it for, in the middle of its setup."""
    say(ask("$w = (Get-WinEvent -FilterHashtable @{LogName='System'; Id=1074} -ErrorAction 0 | ? Message -match 'taskhostw' | select -First 1).TimeCreated; if ($w) { "
            "Get-ScheduledTask | Get-ScheduledTaskInfo -ErrorAction 0 | ? { $_.LastRunTime -gt $w.AddMinutes(-4) -and $_.LastRunTime -lt $w.AddMinutes(1) } | "
            "% { $_.LastRunTime.ToString('HH:mm:ss') + ' ' + $_.TaskPath + $_.TaskName }; "
            "Get-WinEvent -FilterHashtable @{LogName='System'; StartTime=$w.AddMinutes(-4); EndTime=$w.AddSeconds(5)} -ErrorAction 0 | select -First 40 | "
            "% { $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.ProviderName + ' ' + $_.Id + ' ' + ($_.Message -replace '\\s+', ' ') }; "
            "Select-String C:\\Windows\\INF\\setupapi.dev.log -Pattern 'reboot|restart' | select -Last 20 | % Line }"))


def stop():
    """By the button. 26H2 breaks that off now and then, and is locked: then by the battery."""
    began = time.time()
    p = pc("stop", "--battery", "win")
    for i in range(80): # it may have something else to do first
        if " off " in pc("ls").stdout:
            break
        if i == 0:
            say("it is not off yet:", p.stdout + p.stderr)
        picture(f"off-{i:02d}", always=i == 0)
        if i == 24:  # once it had left its desktop and stayed at the clock with the picture
            explain()
            try:
                say("what it says:", once("Get-WinEvent -FilterHashtable @{LogName='System'} -MaxEvents 40 | % { $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.ProviderName + ' ' + $_.Id + ' ' + ($_.Message -replace '\\s+', ' ') }", 200))
            except OSError as e:
                say("what it says:", e)
            say("the button once more:", pc("stop", "--battery", "win").stderr)
        time.sleep(15)
    check("the power button", " off " in pc("ls").stdout, f"{time.time() - began:.0f} s", p.stdout + p.stderr)


def devices():
    problems = ask("Get-CimInstance Win32_PnPEntity | ? { $_.ConfigManagerErrorCode -ne 0 } | % { $_.DeviceID + ' ' + $_.ConfigManagerErrorCode }")
    check("every device has its driver", problems == "", problems)


def clock():
    d = abs(float(ask("[DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()")) / 1000 - time.time())
    check("the clock", d < 5, f"{d:.1f} s")


def internet():
    got = ask("(Invoke-WebRequest -UseBasicParsing http://www.msftconnecttest.com/connecttest.txt).Content")
    check("the internet", "Microsoft Connect Test" in got, got[:300])
    got = ask("(Invoke-WebRequest -UseBasicParsing https://www.microsoft.com/robots.txt).StatusCode")
    check("with TLS", got == "200", got[:300])
    got = ask("$w = [Diagnostics.Stopwatch]::StartNew(); $n = (New-Object Net.WebClient).DownloadData('http://10.0.2.2:18999/').Length; $n; [int]($n / 1e6 / $w.Elapsed.TotalSeconds)").split()
    check("what is allowed in the local network", got[:1] == [str(MUCH)], *got[1:2], "MB/s")
    before = trips()
    got = ask("curl.exe -s -o NUL -w '%{size_download} %{speed_download}' http://10.0.2.2:18999/").split()
    after = trips()
    check("the same with curl", got[:1] == [str(MUCH)], round(float(got[1]) / 1e6), "MB/s, for each MB out for", ", ".join(f"{k} {(after[k] - before.get(k, 0)) * 1e6 / MUCH:.0f}" for k in after if after[k] > before.get(k, 0)))


def walls():
    mine = [a for a in subprocess.run(["sys"], capture_output=True, text=True).stdout.replace(',', ' ').split() if re.fullmatch(r"\d+\.\d+\.\d+\.\d+(/\d+)?", a)]
    for a in {x.split("/")[0] for x in mine} | {"127.0.0.1", "10.77.0.1", "10.0.2.2", "10.0.2.3", "192.168.1.1", "169.254.169.254"}:
        ports = "17779,8000,22,53,80,18998" if a != "127.0.0.1" else "17779"
        got = ask(f"foreach ($p in {ports}) {{ $c = New-Object Net.Sockets.TcpClient; try {{ if ($c.ConnectAsync('{a}', $p).Wait(3000)) {{ \"open $p\" }} }} catch {{}} finally {{ $c.Close() }} }}")
        # The small router of its own answers questions about names, and that is all there is.
        check(f"no way to {a}", got == ("open 53" if a == "10.77.0.1" else ""), got)


def disk():
    got = ask("$b = New-Object byte[] 4194304; $r = New-Object Random 1; $r.NextBytes($b); $f = [IO.File]::Create('C:\\big'); $w = [Diagnostics.Stopwatch]::StartNew();"
              "1..128 | % { $f.Write($b, 0, $b.Length) }; $f.Flush($true); $f.Close(); [int](512 / $w.Elapsed.TotalSeconds); (Get-FileHash C:\\big).Hash;"
              "$s = [Security.Cryptography.SHA256]::Create(); 1..128 | % { [void]$s.TransformBlock($b, 0, $b.Length, $null, 0) }; [void]$s.TransformFinalBlock($b, 0, 0);"
              "-join ($s.Hash | % { $_.ToString('X2') }); del C:\\big", 600).split()
    check("512 MB on its disk", len(got) == 3 and got[1] == got[2], *got[:1], "MB/s")


def notepad(patience):
    """Opens it as a person does, and says whether that worked."""
    pc("type", "win", "win+r")  # no "esc" before: should it start just now, that opens the firmware's setup
    time.sleep(patience)
    pc("type", "win", *"notepad", "enter")
    time.sleep(15 + patience)
    if "notepad" not in ask("(Get-Process).Name").lower():
        return False
    picture("notepad")
    ask("Stop-Process -Name notepad* -Force") # without it asks whether it really should
    return True


def keyboard():
    check("the keyboard", any(notepad(patience) for patience in (5, 20, 60)))


def again():
    """Off with itself, and on again."""
    boot = "(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToString('u')"
    before = ask(boot)
    try:
        once("Restart-Computer -Force", 60)  # not twice
    except OSError:
        pass
    for _ in range(60):
        time.sleep(10)
        if (now := ask(boot)) != before:
            return check("a restart", True, before, now)
    check("a restart", False, before, now)


def quiet(what, rounds):
    """What counts is how quiet it can be, not what it has to do now and then."""
    least = 9.0
    for i in range(rounds):
        a, t = used(), time.time()
        time.sleep(30)
        least = min(least, (used() - a) / (time.time() - t))
        if least < 0.03 and i > 3:
            break
    say(what, f"{100 * least:.1f}% of a processor")
    a, t = trips(), time.time()
    time.sleep(30)
    b, t = trips(), time.time() - t
    say("      out in a second for", ", ".join(f"{k} {(b[k] - a.get(k, 0)) / t:.0f}" for k in b if b[k] - a.get(k, 0) > t))
    return least


def rest():
    cost = "Get-Process | sort CPU -Descending | select -First 7 | % { $_.Name + ' ' + [int]$_.CPU }"
    say("      at work:", ask(cost).replace("\r\n", ", "))
    least = quiet("      as it is", 20)
    if least >= 0.05:
        say("      at work:", ask(cost).replace("\r\n", ", "))
        ask("Set-Service wuauserv -StartupType Disabled; Stop-Service -Force UsoSvc, wuauserv, DoSvc, WSearch, SysMain")
        least = quiet("      without updates and search", 20)
        explain()
    check("rest", least < 0.05, f"{100 * least:.1f}% of a processor")
    say(subprocess.run("free -m; pc ls; du -sh /data/pc/machines/win/disk", shell=True, capture_output=True, text=True).stdout)


def use():
    pc("set", "win", "--installer", "none")
    pc("start", "win")
    wait(60, "started")
    logged_on()
    for f in devices, clock, internet, walls, disk, keyboard, again, rest:
        try:
            f()
        except (OSError, ValueError, IndexError, KeyError) as e:
            check(f.__name__, False, repr(e))
    picture("used")
    stop()


def usb():
    """Its USB devices are taken away and given back all the time, while somebody types and
    moves the pointer: what the driver takes down must not go on by itself."""
    pc("start", "win")
    wait(60, "started")
    logged_on()
    over = threading.Event()

    def hand():
        n = 0
        while not over.is_set():
            n += 1
            pc("type", "win", "esc", f"point:{15000 + n * 37 % 9000},{9000 + n * 53 % 9000}")
    threading.Thread(target=hand, daemon=True).start()
    done, end = 0, time.time() + 60 * int(os.environ.get("USB_MINUTES", 40))
    while time.time() < end:
        try:
            said = once("$d = (Get-PnpDevice -PresentOnly | ? InstanceId -like 'USB\\VID*').InstanceId; $t = Get-Date; $said = @{}; "
                        "while (((Get-Date) - $t).TotalSeconds -lt 60) { foreach ($i in $d) { pnputil /restart-device $i | Out-Null; $said[$LASTEXITCODE] += 1 } }; "
                        "[string][int]$said[0] + ' times, devices: ' + @($d).Count + ', answers: ' + (($said.GetEnumerator() | % { [string]$_.Name + ' x' + $_.Value }) -join ', ')", 900)
        except OSError as e:
            say("no answer:", e)
            explain()
            picture("usb")
            over.set()
            check("devices that come and go", False, f"after {done} times")
            return
        say("     ", said)
        done += int((said.split() or ["0"])[0])
        if " 50 x" in said:  # one was in use, and now it takes none away until it starts again
            ask("Restart-Computer -Force")
            time.sleep(60)
            wait(60, "again")
    over.set()
    check("devices that come and go", done > 200, f"{done} times")
    time.sleep(20)
    keyboard()
    stop()


def idle():
    """Windows is told to let the keyboard and the pointer sleep as soon as nobody uses them, and
    then somebody does, over and over. It stops their ends for that, and wakes them up again."""
    pc("start", "win")
    wait(60, "started")
    logged_on()
    say("told", ask("$k = Get-ChildItem HKLM:\\SYSTEM\\CurrentControlSet\\Enum\\USB -Recurse -ErrorAction 0 | ? { $_.PSChildName -eq 'Device Parameters' -and $_.Name -match 'VID_1B36&PID_000[12]' }; "
                    "foreach ($i in $k) { foreach ($n in 'EnhancedPowerManagementEnabled', 'SelectiveSuspendEnabled', 'AllowIdleIrpInD3', 'DeviceSelectiveSuspended') { Set-ItemProperty -LiteralPath $i.PSPath -Name $n -Value 1 -Type DWord } }; @($k).Count"))
    ask("Restart-Computer -Force")
    time.sleep(60)
    wait(60, "again")
    end, told, n = time.time() + 60 * int(os.environ.get("USB_MINUTES", 40)), 0, 0
    woke = tries = 0
    while time.time() < end:
        n += 1
        for i in range(4):
            pc("type", "win", "esc" if n % 2 else "shift", f"point:{15000 + n * 37 % 9000},{9000 + (n + i) * 53 % 9000}")
        time.sleep(1 + n % 11)
        if n % 10 == 0:
            try:
                once("'here'", 200)
            except OSError as e:
                say("no answer:", e)
                explain()
                picture("idle")
                return check("a pointer that sleeps", False, f"after {n} times")
        if time.time() > told + 240:
            told = time.time()
            explain()
            time.sleep(25)
            woke += notepad(10)
            tries += 1
            say(n, "times, and", woke, "of", tries, "times it heard the keys after that")
    check("a pointer that sleeps", True, f"{n} times")
    check("keys that wake it up", woke == tries, f"{woke} of {tries}")
    stop()


def button():
    """Does it switch itself off within the time it gets when this whole computer goes off, with a
    press every two and a half minutes and a battery that runs out if it does not listen? 26H2 breaks
    it off now and then: "The attempt by user ... to restart/shutdown computer ... failed", said its
    log, and is locked then. And updates take their time. The
    pictures show what it does meanwhile. ENDS: it is told to end programs without asking anybody."""
    end, n, took = time.time() + 60 * int(os.environ.get("USB_MINUTES", 120)), 0, []
    ends = os.environ.get("ENDS") == "1"
    pc("start", "win")
    wait(60, "started")
    while time.time() < end:
        n += 1
        logged_on()
        if ends and n == 1:
            say("ends by itself:", ask("Get-ChildItem Registry::HKEY_USERS | ? { $_.Name -match 'S-1-5-21-[0-9-]+$' } | "
                                       "% { Set-ItemProperty ($_.PSPath + '\\Control Panel\\Desktop') AutoEndTasks '1'; $_.Name }"))
        if n % 2:
            writes()  # signing out takes longer then
        began, shots = time.time(), []
        p = subprocess.Popen(["pc", "stop", "--battery", "win"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        while time.time() < began + 890 and " on " in pc("ls").stdout:
            t = round(time.time() - began)
            shots.append((t, subprocess.run(["pc", "picture", "win"], capture_output=True).stdout))
            time.sleep(3 if t < 60 or t % 150 < 30 else 12)
            if p.poll():  # it has said that it is still on
                p = subprocess.Popen(["pc", "stop", "--battery", "win"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        took.append(round(time.time() - began) if " off " in pc("ls").stdout else "stays")
        say(f"off {n}: ends {ends}:", took[-1])
        if took[-1] == "stays" or took[-1] > 100:
            last = b""
            for t, b in shots:
                if b and b != last:
                    print(f"\nPICTURE closing-{n}-{t:03d} {base64.b64encode(b).decode()}", flush=True)
                last = b
        if took[-1] == "stays":
            picture(f"stays-{n}")
            explain()
            try:
                say("what it says:", once("Get-WinEvent -FilterHashtable @{LogName='System'} -MaxEvents 30 | % { $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.ProviderName + ' ' + $_.Id + ' ' + ($_.Message -replace '\\s+', ' ') }", 200))
            except OSError as e:
                say("what it says:", e)
        p.wait()
        if " on " in pc("ls").stdout:
            pc("stop", "win", "--force")
        pc("start", "win")
        wait(60, "started")
    say(*took)
    check("the button", "stays" not in took, *took)
    stop()


def ended():
    return ask("Get-WinEvent -FilterHashtable @{LogName='System'} -MaxEvents 400 | ? { $_.Id -in 1074, 1073, 41, 6006, 6008, 13, 109, 524, 105, 42, 86 } | select -First 8 | "
               "% { $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.ProviderName + ' ' + $_.Id + ' ' + (($_.Message -replace '\\s+', ' ') + (' ' * 200)).Substring(0, 200).Trim() }")


def off():
    """Somebody has locked it, and then this whole system is switched off: the end of this is that.
    ENDS: it has been locked for half an hour, so that its screen may be dark."""
    pc("set", "win", "--installer", "none")  # as one does; and this service may not read that
    pc("start", "win")
    wait(60, "started")
    logged_on()
    pc("type", "win", "win+l")
    time.sleep(1800 if os.environ.get("ENDS") == "1" else 60)
    check("it is locked", ask("[bool](Get-Process LogonUI -ErrorAction 0)") == "True")
    picture("off")


def after():
    """It is there again by itself. Did it end in order?"""
    wait(60, "after")
    say("the service:", open("/data/system/log/pc.log").read()[-1500:])
    said = ended()
    say("how it ended:", said)
    check("its battery ran out", " 524 " in said)
    check("it ended in order", " 6006 " in said and " 41 " not in said and " 6008 " not in said)
    check("the battery is gone", (left := ask("(Get-CimInstance Win32_Battery).EstimatedChargeRemaining")) == "", left)
    healthy()
    stop()


def locked():
    """What makes a Windows switch itself off that somebody has locked, or that has locked itself?
    It does not listen to the button then. So: what helps?"""
    # That helped in 0 of 85: once, twice, a key before it, Ctrl+Alt+Del before it, Windows'
    # ShutdownWarningDialogTimeout, and a battery that is empty from the start.
    ways = {"once": ["power"], "battery goes down": ["battery:50", 30, "battery:20", 10, "battery:3"],
            "pc stop": ["stop"], "pc stop --battery": ["stop --battery"]}
    end, took, n = time.time() + 60 * int(os.environ.get("USB_MINUTES", 120)), {}, 0
    pc("start", "win")
    wait(60, "started")
    logged_on()
    critical = "(powercfg /qh SCHEME_CURRENT SUB_BATTERY BATACTIONCRIT | sls 'Current DC') -replace '.*: ', ''"
    check("it obeys an empty battery", (now := ask(critical)) == "0x00000003", now)
    if now != "0x00000003":
        say("now it does:", ask("powercfg /setdcvalueindex SCHEME_CURRENT SUB_BATTERY BATACTIONCRIT 3; powercfg /setactive SCHEME_CURRENT; " + critical))
    if os.environ.get("ENDS") == "1":  # Windows' own "forced button shutdown": would that do as well?
        say("forced:", ask("powercfg /setacvalueindex SCHEME_CURRENT SUB_BUTTONS 833a6b62-dfa4-46d1-82f8-e09e34d029d6 1; powercfg /setactive SCHEME_CURRENT; "
                           "powercfg /qh SCHEME_CURRENT SUB_BUTTONS 833a6b62-dfa4-46d1-82f8-e09e34d029d6 | sls 'Current AC'"))
    while time.time() < end:
        for rest in (20, 420):
            for way, steps in ways.items():
                n += 1
                if ask("[bool](Get-Process LogonUI -ErrorAction 0)") != "True":
                    pc("type", "win", "win+l")
                time.sleep(rest)
                is_locked = ask("[bool](Get-Process LogonUI -ErrorAction 0)")
                picture(f"locked-{n}", always=n < 12)
                began = time.time()
                for s in steps:
                    if isinstance(s, int):
                        time.sleep(s)
                    elif s.startswith("stop"):
                        p = pc("stop", "win", *s.split()[1:])
                        say(f"{way}: {time.time() - began:.0f} s", p.returncode, p.stdout + p.stderr)
                    else:
                        pc("type", "win", s)
                while time.time() < began + 200 and " on " in pc("ls").stdout:
                    time.sleep(1)
                off = " off " in pc("ls").stdout
                took.setdefault((rest, way), []).append(round(time.time() - began) if off else "stays")
                say(f"locked {is_locked} for {rest} s, {way}:", took[rest, way][-1])
                if not off:
                    picture(f"locked-{n}-stays", always=n < 30)
                    say("its battery:", ask("Get-CimInstance Win32_Battery | % { '' + $_.EstimatedChargeRemaining + ' % ' + $_.BatteryStatus + ' ' + $_.Name }; "
                                            "Get-PnpDevice -PresentOnly -Class Battery, HIDClass, USB -ErrorAction 0 | % { $_.Status + ' ' + $_.FriendlyName + ' ' + $_.InstanceId }"))
                else:
                    pc("start", "win")
                    wait(60, "started")
                    say("how it ended:", ended())
                    for _ in range(30):
                        time.sleep(10)
                        if ask("(Get-Process explorer, LogonUI -ErrorAction 0).Name") == "explorer":
                            break
                    time.sleep(20)
    for (rest, way), t in took.items():
        say(f"all: {rest} s, {way}:", *t)
    check("locked", True)
    stop()


def writes():
    ask("Start-Process powershell -WindowStyle Hidden -ArgumentList '-Command', '1..100000 | % { [IO.File]::WriteAllBytes(''C:\\file'' + ($_ % 300), (New-Object byte[] 300000)) }'")
    time.sleep(8)


def healthy():
    for _ in range(4):  # it wants a copy of the moment for that, and soon after a start there is none
        said = ask("chkdsk C: /scan", 900)
        if "snapshot" not in said:
            break
        say("no copy to look at yet")
        time.sleep(90)
    check("its disk", "found no problems" in said, "" if "found no problems" in said else said[-800:])


def plug():
    """The plug is pulled twice in the middle of writing: that of the PC, then that of all."""
    pc("start", "win")
    wait(60, "started")
    logged_on()
    writes()
    p = pc("stop", "win", "--force")
    check("pulled", p.returncode == 0 and " off " in pc("ls").stdout, p.stderr)
    pc("start", "win")
    wait(60, "after the plug")
    healthy()
    writes()
    end("plug")
    os.system("sleep 1; echo b > /proc/sysrq-trigger")  # nothing is told, nobody is waited for


REPAIR = [32, 103, 178]  # the blue of "Automatic Repair couldn't repair your PC"


def corner():
    """The colour of the screen's first point. No filter of a PNG changes that one."""
    b = subprocess.run(["pc", "picture", "win"], capture_output=True).stdout
    data, i = b"", 8
    while i + 8 <= len(b):
        n = int.from_bytes(b[i:i + 4], "big")
        if b[i + 4:i + 8] == b"IDAT":
            data += b[i + 8:i + 8 + n]
        i += 12 + n
    return list(zlib.decompressobj().decompress(data, 4)[1:]) if data else None


def returns(name, minutes=50):
    """Is it there again? "here", "repair": it offers that instead, "off", or "late"."""
    begin = shown = time.time()
    help = begin + 900
    while time.time() < begin + 60 * minutes:
        try:
            if once("'here'", 30) == "here":
                say(name, "here after", round(time.time() - begin), "s")
                return "here"
        except OSError:
            pass
        if " on " not in pc("ls").stdout:
            return "off"
        if corner() == REPAIR:
            time.sleep(5)
            picture(name + "-repair")
            return "repair"
        if time.time() > shown + 15:
            shown = time.time()
            picture(f"{name}-{int(shown - begin):04d}", always=False)
        if time.time() > help:
            help = time.time() + 900
            helper()
        time.sleep(5)
    picture(name + "-late")
    return "late"


def starts():
    """It is started over and over, and each time it has to be in its network soon. Once, after
    more than fifty starts, it was not: it had asked for its address and got none, it seems."""
    pc("start", "win")
    wait(60, "started")
    logged_on()
    # Else it would offer to repair itself: a start that ends that early is a bad one to it.
    say(ask("bcdedit /set '{current}' recoveryenabled no; bcdedit /set '{current}' bootstatuspolicy ignoreallfailures"))
    stop()  # only then is that on the disk for sure
    pc("start", "win")
    say(returns("told"))
    end, took, odd, repairs = time.time() + 60 * int(os.environ.get("START_MINUTES", 200)), [], [], 0
    word = lambda: ([l for l in pc("log", "win").stdout.splitlines() if "it is in its network" in l] or [""])[-1]
    while time.time() < end:
        time.sleep((0, 7, 25)[len(took) % 3])
        before = word()
        pc("stop", "win", "--force")
        pc("start", "win")
        began = time.time()
        while time.time() < began + 400 and word() == before and corner() != REPAIR:
            time.sleep(1)
        if corner() == REPAIR:
            repairs += 1  # that is no Windows, and not what we look for here
            say("a repair instead")
            continue
        took.append(round(time.time() - began))
        if len(took) % 10 == 0:
            say(len(took), "starts, seconds until it was in its network:", *took[-10:])
        if word() != before:
            continue
        odd.append(len(took))
        say("ODD start", len(took))
        picture(f"start{len(took)}")
        explain()
        how = returns(f"start{len(took)}", 20)
        say("then:", how, word() != before)
        explain()
        if how != "here":
            pc("stop", "win", "--force")
            pc("start", "win")
            say("and then:", returns(f"start{len(took)}-again"))
        say(ask(f"Get-WinEvent -FilterHashtable @{{LogName='System'; StartTime=(Get-Date).AddSeconds(-{time.time() - began + 60:.0f})}} -ErrorAction 0 | sort TimeCreated | select -First 150 | "
                "% { $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.Level + ' ' + $_.ProviderName + ' ' + $_.Id + ' ' + ($_.Message -replace '\\s+', ' ') }"))
    say("all:", *sorted(took), "and", repairs, "repairs")
    say(returns("the last"))
    healthy()
    check("each time in its network", not odd, f"{len(took)} starts", *odd)
    stop()


def tells():
    """What it knows about its last start and its last end, and whether updates are half done."""
    say(ask("Get-WinEvent -FilterHashtable @{LogName='System'; StartTime=(Get-CimInstance Win32_OperatingSystem).LastBootUpTime} -ErrorAction 0 | "
            "? { $_.ProviderName -match 'Kernel-Boot|Ntfs|EventLog|disk|stornvme|Kernel-Power|BugCheck' -and $_.Level -le 4 } | sort TimeCreated | select -First 25 | "
            "% { $_.TimeCreated.ToString('HH:mm:ss') + ' ' + $_.ProviderName + ' ' + $_.Id + ' ' + ($_.Message -replace '\\s+', ' ') }; "
            "'half done: ' + (Test-Path 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Component Based Servicing\\RebootPending') + ' ' + (Test-Path C:\\Windows\\WinSxS\\pending.xml) + ' ' + "
            "(Test-Path 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\WindowsUpdate\\Auto Update\\RebootRequired'); "
            "Get-Content C:\\Windows\\System32\\LogFiles\\Srt\\SrtTrail.txt -ErrorAction 0"))


def pulls():
    """The PC's plug is pulled over and over, each time at another moment, and it has to be there
    again. Once it offered to repair itself instead. Whoever goes on from there as a person would,
    sees whether that was needed; then it tells what it had found."""
    pc("start", "win")
    wait(60, "started")
    end, n, odd = time.time() + 60 * int(os.environ.get("PULL_MINUTES", 140)), 0, []
    while time.time() < end:
        n += 1
        tells()
        # Two starts in a row that end early are a reason for a repair by Windows' own rules.
        time.sleep(150)
        if n % 3:
            writes()
        time.sleep((0, 3, 20, 55, 90)[n % 5])
        say("pulled", n, pc("stop", "win", "--force").stderr)
        pc("start", "win")
        how = returns(f"pull{n}")
        for i in range(3):
            if how == "here":
                break
            odd.append(f"{n}: {how}")
            say("ODD", odd[-1])
            if how == "repair" and i == 0:
                # "Advanced options", and there the first thing is "Continue".
                pc("type", "win", "tab", "enter")
                time.sleep(10)
                picture(f"pull{n}-options")
                pc("type", "win", "enter")
            else:
                explain()
                pc("stop", "win", "--force")
                pc("start", "win")
            how = returns(f"pull{n}-{i}")
        if how != "here":
            check("it is there again", False, f"after {n} times:", *odd)
            return
        healthy()
    tells()
    check("each time by itself", not odd, f"{n} times", *odd)
    stop()


def back():
    """After that everything comes back by itself."""
    wait(60, "back")
    healthy()
    stop()


def end(part):
    if bad:
        print(pc("log", "win").stdout[-3000:])
        sys.exit("WINDOWS FAIL " + ", ".join(bad))
    print(f"WINDOWS PASS {part}", flush=True)


if sys.argv[1] == "inside":
    part, memory, cpus, minutes = sys.argv[2], *map(int, sys.argv[3:6])
    whole() if part in ("off", "after") else service()
    {"install": lambda: install(memory, cpus, minutes), "use": use, "usb": usb, "idle": idle, "button": button, "locked": locked, "off": off, "after": after, "pulls": pulls, "starts": starts, "plug": plug, "back": back}[part]()
    end(part)
else:
    host(sys.argv[1], sys.argv[2], sys.argv[3:] or ["install", "use", "plug", "back"])
