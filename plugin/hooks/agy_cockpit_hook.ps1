[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$eventName = ""
try {
  $raw = [Console]::In.ReadToEnd()
  if ($raw -and $raw.Trim().Length -gt 0) {
    # Fast path: delegate directly to native shadow binary `--hook` (reads stdin JSON, auto-boots detached daemon, sends X-Agy-Token).
    $shadowExe = Join-Path $env:USERPROFILE ".agy-cockpit\bin\agy-cockpit-server.exe"
    if (Test-Path $shadowExe) {
      $out = $raw | & $shadowExe --hook 2>$null
      if ($out -and $out.Trim().Length -gt 0) {
        [Console]::Out.Write($out.Trim())
        exit 0
      }
    }

    # Stock Windows PowerShell 5.1 fallback when shadow binary is not staged yet.
    $inObj = $raw | ConvertFrom-Json
    if ($inObj.hookEventName) { $eventName = [string]$inObj.hookEventName }
    if ($eventName -eq "PreInvocation" -and $null -ne $inObj.invocationNum -and [int]$inObj.invocationNum -gt 0) {
      [Console]::Out.Write('{}')
      exit 0
    }
    $convId = if ($inObj.conversationId) { [string]$inObj.conversationId } else { [string]$env:ANTIGRAVITY_CONVERSATION_ID }
    $wsPaths = @()
    if ($inObj.workspacePaths) { $wsPaths = @($inObj.workspacePaths | ForEach-Object { [string]$_ }) }
    $cwdVal = if ($inObj.cwd) { [string]$inObj.cwd } else { "" }
    $editedPath = ""
    if ($inObj.toolCall -and $inObj.toolCall.args -and $inObj.toolCall.args.Path) {
      $editedPath = [string]$inObj.toolCall.args.Path
    }

    $agyDir = Join-Path $env:USERPROFILE ".agy-cockpit"
    $port = if ($env:AGY_COCKPIT_PORT) {
      [string]$env:AGY_COCKPIT_PORT
    } elseif (Test-Path (Join-Path $agyDir "port.cfg")) {
      (Get-Content -Raw -Path (Join-Path $agyDir "port.cfg") -ErrorAction SilentlyContinue).Trim()
    } else {
      "4320"
    }
    if (-not ($port -match '^\d+$')) { $port = "4320" }
    $uri = "http://127.0.0.1:$port/api/bridge/hook"
    $tokPath = Join-Path $agyDir "auth.token"
    $headers = @{}
    if (Test-Path $tokPath) {
      $tok = (Get-Content -Raw -Path $tokPath -ErrorAction SilentlyContinue).Trim()
      if ($tok) { $headers["X-Agy-Token"] = $tok }
    }

    $payload = @{
      event = $eventName
      conversation_id = $convId
      workspace_paths = $wsPaths
      cwd = $cwdVal
      edited_path = $editedPath
      ls_address = [string]$env:ANTIGRAVITY_LS_ADDRESS
      csrf_token = [string]$env:ANTIGRAVITY_CSRF_TOKEN
      agy_project_id = [string]$env:ANTIGRAVITY_PROJECT_ID
    } | ConvertTo-Json -Depth 5 -Compress
    $bytes = [Text.Encoding]::UTF8.GetBytes($payload)

    $logPath = Join-Path $agyDir "hook.log"
    function Write-HookLog([string]$msg) {
      try {
        New-Item -ItemType Directory -Force -Path $agyDir | Out-Null
        if ((Test-Path $logPath) -and ((Get-Item $logPath).Length -ge 262144)) {
          Move-Item -Force -Path $logPath -Destination "$logPath.old" -ErrorAction SilentlyContinue
        }
        $ts = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
        Add-Content -Path $logPath -Value "[$ts] [pid=$PID] $msg" -Encoding UTF8 -ErrorAction SilentlyContinue
      } catch { }
    }

    try {
      $null = Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType "application/json; charset=utf-8" -Body $bytes -TimeoutSec 1 -ErrorAction Stop
    } catch {
      # Only cold-boot daemon when unreachable (no HTTP response). Never spawn on HTTP 4xx/5xx (e.g. 401).
      if ($null -ne $_.Exception.Response) {
        $code = try { [int]$_.Exception.Response.StatusCode } catch { 0 }
        Write-HookLog "ps-fallback event=$eventName port=$port HTTP $code token_present=$($headers.ContainsKey('X-Agy-Token')); skipping daemon launch"
      } else {
        $candidates = @($shadowExe)
        if ($env:AGY_COCKPIT_BIN) { $candidates += $env:AGY_COCKPIT_BIN }
        if ($env:CARGO_TARGET_DIR) { $candidates += (Join-Path $env:CARGO_TARGET_DIR "release\agy-cockpit-server.exe") }
        $cargoBin = Join-Path $env:USERPROFILE ".cargo\bin\agy-cockpit-server.exe"
        $candidates += $cargoBin
        $cmdHit = Get-Command "agy-cockpit-server.exe" -ErrorAction SilentlyContinue
        if ($cmdHit) { $candidates += $cmdHit.Source }
        $candidates += (Join-Path $PSScriptRoot "..\..\target\release\agy-cockpit-server.exe")

        $serverExe = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
        if ($serverExe) {
          Write-HookLog "ps-fallback event=$eventName port=$port unreachable; launching hidden daemon"
          New-Item -ItemType Directory -Force -Path $agyDir | Out-Null
          Start-Process -FilePath $serverExe -ArgumentList "--daemon","--port",$port -WorkingDirectory $agyDir -WindowStyle Hidden | Out-Null
          for ($i = 0; $i -lt 6; $i++) {
            Start-Sleep -Milliseconds 150
            if (Test-Path $tokPath) {
              $tok = (Get-Content -Raw -Path $tokPath -ErrorAction SilentlyContinue).Trim()
              if ($tok) { $headers["X-Agy-Token"] = $tok }
            }
            try {
              $null = Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType "application/json; charset=utf-8" -Body $bytes -TimeoutSec 1 -ErrorAction Stop
              break
            } catch {
              if ($null -ne $_.Exception.Response) {
                $code = try { [int]$_.Exception.Response.StatusCode } catch { 0 }
                Write-HookLog "ps-fallback event=$eventName port=$port post-launch HTTP $code"
                break
              }
            }
          }
        }
      }
    }
  }
} catch {
  # Fail open silently
}

if ($eventName -eq "Stop") {
  [Console]::Out.Write('{"decision":"allow"}')
} else {
  [Console]::Out.Write('{}')
}
exit 0
