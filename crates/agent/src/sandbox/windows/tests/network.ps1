# Fixed workload passed to powershell.exe by the ignored guest test.
# Only public traffic is a TCP handshake and DNS questions for example.com.
$ErrorActionPreference = 'Stop'
function Test-Request($label, [scriptblock]$request) {
    try {
        & $request
        "$label=yes"
    } catch {
        $global:LASTEXITCODE = 0
        $reason = $_.Exception.GetBaseException()
        "$label=no $($reason.GetType().Name) $($reason.Message)"
    }
}
function Test-ConnectionOnly($address, $port) {
    $client = [Net.Sockets.TcpClient]::new()
    try {
        if (-not $client.ConnectAsync([Net.IPAddress]::Parse($address), $port).Wait(4000)) {
            throw 'connect timeout'
        }
    } finally { $client.Dispose() }
}
Test-Request tcp { Test-ConnectionOnly '1.1.1.1' 443 }
Test-Request udp {
    $dns = [Net.Sockets.UdpClient]::new()
    try {
        $dns.Client.ReceiveTimeout = 4000
        $dns.Connect([Net.IPAddress]::Parse('1.1.1.1'), 53)
        # One IN A question, no EDNS client information. Require a matching answer.
        [byte[]] $query = @(34,51,1,0,0,1,0,0,0,0,0,0,7,101,120,97,109,112,108,101,3,99,111,109,0,0,1,0,1)
        [void]$dns.Send($query, $query.Length)
        $from = $null
        $reply = $dns.Receive([ref]$from)
        if ($reply.Length -lt 29 -or $reply[0] -ne 34 -or $reply[1] -ne 51 -or
            ($reply[2] -band 128) -eq 0 -or ($reply[3] -band 15) -ne 0 -or $reply[7] -eq 0) {
            throw 'no matching UDP answer'
        }
    } finally { $dns.Dispose() }
}
Test-Request dns {
    $lookup = [Net.Dns]::GetHostAddressesAsync('example.com.')
    if (-not $lookup.Wait(5000) -or $lookup.Result.Length -lt 1) { throw 'no DNS result' }
}
Test-Request lan_tcp { Test-ConnectionOnly 'LAN_IP' TCP_PORT }
Test-Request lan_udp {
    $local = [Net.Sockets.UdpClient]::new()
    try {
        $local.Connect([Net.IPAddress]::Parse('LAN_IP'), UDP_PORT)
        [void]$local.Send([byte[]]@(), 0)
    } finally { $local.Dispose() }
}
Test-Request proxy {
    $env:http_proxy = 'http://127.0.0.1:PROXY_PORT'
    $env:no_proxy = ''
    $headers = & curl.exe -q --max-time 4 --silent --head http://example.invalid/
    if ($LASTEXITCODE -ne 0 -or $headers[0] -notmatch '^HTTP/1.1 204') { throw "curl exit $LASTEXITCODE" }
}
