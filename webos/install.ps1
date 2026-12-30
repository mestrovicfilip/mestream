# Puts Mestream on an LG TV, step by step. Needs nothing but Windows itself:
# it finds the TV, fetches the latest release and installs it.
#
#   .\install.ps1                        asks for everything it needs
#   .\install.ps1 -Package FILE.ipk      installs a package you built yourself
#   .\install.ps1 -Address 192.168.1.20  skips the search for the TV
param([string]$Package, [string]$Address)

# In a scope of its own, so that nothing is left behind in the terminal when
# this is run straight from the web.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $appId = 'com.mestapps.mestream'
    $releases = 'https://api.github.com/repos/mestrovicfilip/mestream/releases/latest'
    # Where a TV in Developer Mode accepts connections, and where it hands out its key.
    $sshPort = 9922
    $keyPort = 9991

    function Write-Step($number, $text) { Write-Host "`n[$number/4] $text" -ForegroundColor Green }

    function Find-OpenSsh($name) {
        $own = Join-Path $env:SystemRoot "System32\OpenSSH\$name.exe"
        if (Test-Path $own) { return $own }
        $other = Get-Command "$name.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $other) {
            throw "Windows' OpenSSH client is missing. Add it under Settings > System > Optional features, then run this again."
        }
        $other.Source
    }

    # Every address on this PC's own network that answers where a TV in Developer Mode does.
    function Find-Tv {
        $networks = Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway } |
            ForEach-Object { $_.IPv4Address.IPAddress -replace '\.\d+$', '' } | Select-Object -Unique
        $attempts = foreach ($network in $networks) {
            foreach ($last in 1..254) {
                $client = New-Object Net.Sockets.TcpClient
                $ip = "$network.$last"
                try { @{ Ip = $ip; Client = $client; Attempt = $client.BeginConnect($ip, $sshPort, $null, $null) } } catch { $client.Close() }
            }
        }
        Start-Sleep -Milliseconds 2000
        foreach ($attempt in $attempts) {
            if ($attempt.Attempt.IsCompleted -and $attempt.Client.Connected) { $attempt.Ip }
            $attempt.Client.Close()
        }
    }

    function Select-Tv {
        while ($true) {
            Write-Host 'Looking for the TV...'
            $found = @(Find-Tv)
            if ($found.Count -eq 1) {
                Write-Host "Found a TV at $($found[0])."
                return $found[0]
            }
            if ($found.Count -gt 1) { Write-Host "Found several: $($found -join ', ')" }
            else { Write-Host 'No TV in Developer Mode answered.' -ForegroundColor Yellow }
            $typed = (Read-Host "Type the TV's IP address (the Developer Mode app shows it), or press Enter to search again").Trim()
            $parsed = $null
            if ($typed -match '^\d+\.\d+\.\d+\.\d+$' -and [Net.IPAddress]::TryParse($typed, [ref]$parsed)) { return $typed }
            if ($typed) { Write-Host 'That is not an IP address.' -ForegroundColor Yellow }
        }
    }

    function Get-Package($folder) {
        try { $release = Invoke-RestMethod $releases -Headers @{ 'User-Agent' = 'mestream-installer' } }
        catch { throw "GitHub could not be reached: $($_.Exception.Message)" }
        $asset = $release.assets | Where-Object { $_.name -like '*.ipk' } | Select-Object -First 1
        if (-not $asset) {
            throw "The latest release ($($release.tag_name)) does not contain the TV app. Build it yourself (see the README) and run this again with -Package FILE.ipk."
        }
        Write-Host "Downloading $($asset.name)..."
        $file = Join-Path $folder $asset.name
        Invoke-WebRequest $asset.browser_download_url -OutFile $file -UseBasicParsing
        if ($asset.digest -like 'sha256:*' -and (Get-FileHash $file -Algorithm SHA256).Hash -ne $asset.digest.Substring(7)) {
            throw 'The download is damaged. Run this again.'
        }
        $file
    }

    # The TV's key, unlocked with the passphrase its Developer Mode app shows.
    function Get-Key($tv, $folder) {
        $locked = Join-Path $folder 'locked'
        while ($true) {
            try { Invoke-WebRequest "http://${tv}:$keyPort/webos_rsa" -OutFile $locked -UseBasicParsing -TimeoutSec 10; break }
            catch {
                Write-Host 'The TV does not hand out its key.' -ForegroundColor Yellow
                [void](Read-Host "In the TV's Developer Mode app turn on Key Server, leave the app open, and press Enter")
            }
        }
        $key = Join-Path $folder 'key'
        while ($true) {
            $passphrase = (Read-Host 'Type the Passphrase shown in the Developer Mode app (capital letters matter)').Trim()
            if ($passphrase -match '^[0-9A-Za-z]+$') {
                Copy-Item $locked $key -Force
                $run = Start-Process $keygen "-q -p -P $passphrase -N `"`" -f `"$key`"" -Wait -PassThru -WindowStyle Hidden
                if ($run.ExitCode -eq 0) { return $key }
            }
            Write-Host 'That is not the right passphrase.' -ForegroundColor Yellow
        }
    }

    # Starts a command on the TV. What it reads and writes is up to the caller.
    function Start-OnTv($command) {
        $start = New-Object Diagnostics.ProcessStartInfo $ssh
        # Older TVs only know methods that OpenSSH no longer offers by itself.
        $start.Arguments = "-T -p $sshPort -i `"$key`" -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=10 " +
            '-o StrictHostKeyChecking=no -o UserKnownHostsFile=NUL -o LogLevel=ERROR ' +
            '-o HostKeyAlgorithms=+ssh-rsa -o PubkeyAcceptedAlgorithms=+ssh-rsa ' +
            '-o KexAlgorithms=+diffie-hellman-group14-sha1,diffie-hellman-group1-sha1 ' +
            "prisoner@$tv `"$($command -replace '"', '\"')`""
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        [Diagnostics.Process]::Start($start)
    }

    # Runs a command on the TV, optionally feeding it a file, and returns what it printed.
    function Invoke-OnTv($command, $file) {
        $process = Start-OnTv $command
        $complaints = $process.StandardError.ReadToEndAsync()
        $answer = $process.StandardOutput.ReadToEndAsync()
        try {
            if ($file) {
                $content = [IO.File]::OpenRead($file)
                try { $content.CopyTo($process.StandardInput.BaseStream) } finally { $content.Close() }
            }
            $process.StandardInput.Close()
        }
        catch [IO.IOException] { } # The connection broke off; the exit code below says so.
        $process.WaitForExit()
        if ($process.ExitCode -ne 0) {
            $complaint = $complaints.Result.Trim()
            throw "The TV did not accept that: $(if ($complaint) { $complaint } else { 'it closed the connection' })"
        }
        $answer.Result
    }

    # Asks the TV to install the package and waits until it says how that went.
    function Install-OnTv($remote) {
        $request = "{`"id`":`"com.ares.defaultName`",`"ipkUrl`":`"$remote`",`"subscribe`":true}"
        # The TV keeps reporting for as long as the input stays open.
        $process = Start-OnTv "/usr/bin/luna-send-pub -i luna://com.webos.appInstallService/dev/install '$request'"
        $deadline = (Get-Date).AddMinutes(3)
        $said = ''
        try {
            while ($true) {
                $line = $process.StandardOutput.ReadLineAsync()
                $left = [int][Math]::Max(0, ($deadline - (Get-Date)).TotalMilliseconds)
                if (-not $line.Wait($left)) { throw 'The TV did not finish installing within 3 minutes.' }
                if ($null -eq $line.Result) { throw "The TV broke off the installation. $($process.StandardError.ReadToEnd().Trim())" }
                $said += $line.Result
                $reason = if ($said -match '"(?:reason|errorText)"\s*:\s*"([^"]+)"') { $Matches[1] } else { 'no reason given' }
                if ($said -match '"state"\s*:\s*"[^"]*failed' -or $said -match '"returnValue"\s*:\s*false') {
                    throw "The TV refused the app: $reason"
                }
                if ($said -match '"state"\s*:\s*"(installed|success)') { return }
            }
        }
        finally {
            if (-not $process.HasExited) { $process.Kill() }
        }
    }

    # Opens the app. Right after installing, the TV can need a moment before it
    # knows the app. If it never does, the user can still open it by hand.
    function Start-Mestream {
        foreach ($attempt in 1..5) {
            Start-Sleep -Seconds 1
            try { $answer = Invoke-OnTv "/usr/bin/luna-send-pub -n 1 luna://com.webos.applicationManager/launch '{`"id`":`"$appId`"}'" } catch { continue }
            if ($answer -match '"returnValue"\s*:\s*true') { return }
        }
    }

    $ssh = Find-OpenSsh 'ssh'
    $keygen = Find-OpenSsh 'ssh-keygen'
    $folder = Join-Path ([IO.Path]::GetTempPath()) "mestream-$([Guid]::NewGuid())"
    [void](New-Item -ItemType Directory $folder)
    try {
        if ($Package) { $Package = (Resolve-Path $Package).Path }

        Write-Host 'This installs Mestream on an LG TV.'
        Write-Step 1 'Get Mestream'
        if (-not $Package) { $Package = Get-Package $folder }
        Write-Host "Using $(Split-Path -Leaf $Package)."

        Write-Step 2 'Prepare the TV'
        Write-Host @'
LG's store does not carry Mestream, so the TV has to be in Developer Mode:
  1. Create a free account at https://webostv.developer.lge.com
  2. On the TV, install the app "Developer Mode" from LG's store and sign in
     to it with that account.
  3. In the app turn on "Dev Mode Status". The TV restarts.
  4. Open the app again, turn on "Key Server", and leave the app open.
The TV and this PC have to be on the same network.
'@
        [void](Read-Host 'Press Enter when that is done')

        Write-Step 3 'Connect to the TV'
        $tv = if ($Address) { $Address } else { Select-Tv }
        $key = Get-Key $tv $folder
        [void](Invoke-OnTv 'true')
        Write-Host 'Connected.'

        Write-Step 4 'Install'
        Write-Host 'Copying to the TV...'
        $remote = '/media/developer/temp/mestream-install.ipk'
        $arrived = Invoke-OnTv "mkdir -p /media/developer/temp && cat > $remote && md5sum $remote" $Package
        if (($arrived -split '\s')[0] -ne (Get-FileHash $Package -Algorithm MD5).Hash) { throw 'The copy on the TV is damaged. Run this again.' }
        Write-Host 'Installing...'
        try { Install-OnTv $remote } finally { try { [void](Invoke-OnTv "rm -f $remote") } catch { } }
        Start-Mestream

        Write-Host "`nDone: Mestream is on the TV, among its other apps." -ForegroundColor Green
        Write-Host @'
Developer Mode runs out after a while, and the TV then removes the app. To keep
it, open the Developer Mode app now and then and choose to extend the time.
To update Mestream later, run this again. Your sign-in and settings stay.
'@
    }
    catch {
        Write-Host "`n$($_.Exception.Message)" -ForegroundColor Red
        $global:LASTEXITCODE = 1
    }
    finally {
        # The unlocked key is in here.
        Remove-Item $folder -Recurse -Force
    }
}
