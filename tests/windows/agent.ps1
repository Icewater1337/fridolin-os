# Runs in the Windows under test, from each start: does what a line says, answers, goes on.
# Only the machine that tests can reach it.
$l = New-Object Net.Sockets.TcpListener ([Net.IPAddress]::Any), 8000
$l.Start()
while ($true) {
  $c = $l.AcceptTcpClient()
  try {
    $s = $c.GetStream()
    $line = (New-Object IO.StreamReader $s).ReadLine()
    $code = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($line))
    # In a room of its own: it may call its things like ours.
    $out = try { & ([ScriptBlock]::Create($code)) 2>&1 | Out-String -Width 300 } catch { "ERROR $_" }
    $b = [Text.Encoding]::UTF8.GetBytes($out)
    $s.Write($b, 0, $b.Length)
  } catch {} finally { $c.Close() }
}
