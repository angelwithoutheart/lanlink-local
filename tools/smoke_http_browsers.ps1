#requires -Version 5.1
param(
  [string]$Exe = (Join-Path $PSScriptRoot "..\pc\target\release\lanlink.exe"),
  [int]$StartupTimeoutSeconds = 10
)

$ErrorActionPreference = "Stop"
$exePath = [System.IO.Path]::GetFullPath($Exe)
if (-not (Test-Path $exePath)) {
  throw "Release binary not found: $exePath"
}
if (Get-Process -Name "lanlink" -ErrorAction SilentlyContinue) {
  throw "lanlink.exe is already running; stop it before the smoke test"
}

$tempAppData = Join-Path $env:TEMP ("lanlink-smoke-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tempAppData | Out-Null
$logPath = Join-Path $tempAppData "LanLink\lanlink.log"

function Send-Http {
  param(
    [string]$Method,
    [string]$Path,
    [hashtable]$Headers = @{},
    [string]$Body = ""
  )
  $request = [System.Net.HttpWebRequest]::Create("http://127.0.0.1:47821$Path")
  $request.Method = $Method
  $request.Timeout = 5000
  $request.ReadWriteTimeout = 5000
  foreach ($key in $Headers.Keys) {
    $request.Headers[$key] = [string]$Headers[$key]
  }
  if ($Body) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($Body)
    $request.ContentType = "application/json"
    $request.ContentLength = $bytes.Length
    $stream = $request.GetRequestStream()
    try {
      $stream.Write($bytes, 0, $bytes.Length)
    } finally {
      $stream.Dispose()
    }
  }
  try {
    $response = $request.GetResponse()
  } catch [System.Net.WebException] {
    $response = $_.Exception.Response
    if (-not $response) {
      throw
    }
  }
  try {
    $reader = New-Object System.IO.StreamReader($response.GetResponseStream())
    $text = $reader.ReadToEnd()
    $reader.Dispose()
    return [pscustomobject]@{
      Status = [int]$response.StatusCode
      Headers = $response.Headers
      Body = $text
    }
  } finally {
    $response.Dispose()
  }
}

function Assert-Value {
  param($Actual, $Expected, [string]$Label)
  if ($Actual -ne $Expected) {
    throw "$Label`: expected '$Expected', got '$Actual'"
  }
}

$chromeOrigin = "chrome-extension://lkkinnknbimnkdlimlglkpclhlpbmdfi"
$chromeId = "lkkinnknbimnkdlimlglkpclhlpbmdfi"
$zenOrigin = "moz-extension://0f8f0d0e-4a6f-4d89-9b7c-4c3c2f4f5a6b"
$zenId = "lanlink@local.dev"
$pageOrigin = "https://example.com"
$oldAppData = $env:APPDATA
$env:APPDATA = $tempAppData
$process = Start-Process -FilePath $exePath -PassThru
$env:APPDATA = $oldAppData

try {
  $ready = $false
  $deadline = (Get-Date).AddSeconds($StartupTimeoutSeconds)
  while ((Get-Date) -lt $deadline) {
    try {
      $health = Send-Http -Method "GET" -Path "/v1/health"
      if ($health.Status -eq 200) {
        $ready = $true
        break
      }
    } catch {
      Start-Sleep -Milliseconds 200
    }
  }
  if (-not $ready) {
    throw "HTTP API did not start within $StartupTimeoutSeconds s"
  }
  Write-Host "health: OK"

  $preflightHeaders = @{
    "Origin" = $chromeOrigin
    "Access-Control-Request-Method" = "POST"
    "Access-Control-Request-Headers" = "content-type,x-lanlink-extension-id"
  }
  $chromePreflight = Send-Http -Method "OPTIONS" -Path "/v1/extension/register" -Headers $preflightHeaders
  Assert-Value $chromePreflight.Status 204 "Chrome preflight status"
  Assert-Value $chromePreflight.Headers["Access-Control-Allow-Origin"] $chromeOrigin "Chrome preflight ACAO"
  Assert-Value $chromePreflight.Headers["Access-Control-Allow-Private-Network"] "true" "Chrome preflight PNA"
  Assert-Value $chromePreflight.Headers["Vary"] "Origin" "Chrome preflight Vary"
  Write-Host "Chrome preflight: exact origin + PNA + Vary OK"

  $chromeRegister = Send-Http -Method "POST" -Path "/v1/extension/register" -Headers @{
    "Origin" = $chromeOrigin
    "X-LanLink-Extension-Id" = $chromeId
  } -Body '{"v":1,"app_version":"smoke","request_id":"chrome"}'
  Assert-Value $chromeRegister.Status 200 "Chrome register status"
  Assert-Value $chromeRegister.Headers["Access-Control-Allow-Origin"] $chromeOrigin "Chrome register ACAO"
  $chromeToken = ($chromeRegister.Body | ConvertFrom-Json).token
  if (-not $chromeToken) {
    throw "Chrome register returned no token"
  }
  Write-Host "Chrome register: token OK"

  $zenPreflight = Send-Http -Method "OPTIONS" -Path "/v1/extension/register" -Headers @{
    "Origin" = $zenOrigin
    "Access-Control-Request-Method" = "POST"
    "Access-Control-Request-Headers" = "content-type,x-lanlink-extension-id"
  }
  Assert-Value $zenPreflight.Status 204 "Zen preflight status"
  Assert-Value $zenPreflight.Headers["Access-Control-Allow-Origin"] $zenOrigin "Zen preflight ACAO"
  Assert-Value $zenPreflight.Headers["Access-Control-Allow-Private-Network"] "true" "Zen preflight PNA"
  Assert-Value $zenPreflight.Headers["Vary"] "Origin" "Zen preflight Vary"
  Write-Host "Zen preflight: exact moz-extension origin + PNA + Vary OK"

  $zenRegister = Send-Http -Method "POST" -Path "/v1/extension/register" -Headers @{
    "Origin" = $zenOrigin
    "X-LanLink-Extension-Id" = $zenId
  } -Body '{"v":1,"app_version":"smoke","request_id":"zen"}'
  Assert-Value $zenRegister.Status 200 "Zen register status"
  Assert-Value $zenRegister.Headers["Access-Control-Allow-Origin"] $zenOrigin "Zen register ACAO"
  $zenToken = ($zenRegister.Body | ConvertFrom-Json).token
  Assert-Value $zenToken $chromeToken "Shared extension token"
  Write-Host "Zen register: same token OK"

  $handoffBody = '{"v":1,"url":"https://example.com/watch?v=abc","title":"Smoke","position_ms":12345,"video_found":true,"request_id":"smoke"}'
  $zenHandoff = Send-Http -Method "POST" -Path "/v1/handoff/to-phone" -Headers @{
    "Origin" = $zenOrigin
    "X-LanLink-Extension-Id" = $zenId
    "Authorization" = "Bearer $zenToken"
  } -Body $handoffBody
  Assert-Value $zenHandoff.Status 409 "Zen handoff status"
  Assert-Value $zenHandoff.Headers["Access-Control-Allow-Origin"] $zenOrigin "Zen handoff ACAO"
  Assert-Value $zenHandoff.Headers["Access-Control-Allow-Private-Network"] "true" "Zen handoff PNA"
  Assert-Value $zenHandoff.Headers["Vary"] "Origin" "Zen handoff Vary"
  Write-Host "Zen handoff: 409 not_paired with exact CORS OK"

  $noOriginRegister = Send-Http -Method "POST" -Path "/v1/extension/register" -Headers @{
    "X-LanLink-Extension-Id" = $zenId
  } -Body '{"v":1,"request_id":"no-origin"}'
  Assert-Value $noOriginRegister.Status 200 "No-Origin register status"
  Assert-Value $noOriginRegister.Headers["Access-Control-Allow-Origin"] $null "No-Origin register ACAO"
  Write-Host "No-Origin register: accepted without CORS headers OK"

  $noOriginHandoff = Send-Http -Method "POST" -Path "/v1/handoff/to-phone" -Headers @{
    "X-LanLink-Extension-Id" = $zenId
    "Authorization" = "Bearer $zenToken"
  } -Body $handoffBody
  Assert-Value $noOriginHandoff.Status 409 "No-Origin handoff status"
  Assert-Value $noOriginHandoff.Headers["Access-Control-Allow-Origin"] $null "No-Origin handoff ACAO"
  Write-Host "No-Origin handoff: accepted without CORS headers OK"

  $chromeHandoff = Send-Http -Method "POST" -Path "/v1/handoff/to-phone" -Headers @{
    "Origin" = $chromeOrigin
    "X-LanLink-Extension-Id" = $chromeId
    "Authorization" = "Bearer $chromeToken"
  } -Body $handoffBody
  Assert-Value $chromeHandoff.Status 409 "Chrome handoff status"
  Assert-Value $chromeHandoff.Headers["Access-Control-Allow-Origin"] $chromeOrigin "Chrome handoff ACAO"
  Write-Host "Chrome handoff: 409 not_paired with exact CORS OK"

  $pageHandoff = Send-Http -Method "POST" -Path "/v1/handoff/to-phone" -Headers @{
    "Origin" = $pageOrigin
    "X-LanLink-Extension-Id" = $zenId
    "Authorization" = "Bearer $zenToken"
  } -Body $handoffBody
  Assert-Value $pageHandoff.Status 409 "Page-origin handoff status"
  Assert-Value $pageHandoff.Headers["Access-Control-Allow-Origin"] $pageOrigin "Page-origin handoff ACAO"
  Write-Host "Gecko page-origin handoff with token: exact CORS OK"

  $pagePreflight = Send-Http -Method "OPTIONS" -Path "/v1/handoff/to-phone" -Headers @{
    "Origin" = $pageOrigin
    "Access-Control-Request-Method" = "POST"
    "Access-Control-Request-Headers" = "content-type,authorization,x-lanlink-extension-id"
  }
  Assert-Value $pagePreflight.Status 204 "Page-origin preflight status"
  Assert-Value $pagePreflight.Headers["Access-Control-Allow-Origin"] $pageOrigin "Page-origin preflight ACAO"
  Assert-Value $pagePreflight.Headers["Access-Control-Allow-Private-Network"] "true" "Page-origin preflight PNA"
  Assert-Value $pagePreflight.Headers["Vary"] "Origin" "Page-origin preflight Vary"
  Write-Host "Page-origin preflight without extension-id value: exact CORS OK"

  $pagePreflightNoAuth = Send-Http -Method "OPTIONS" -Path "/v1/handoff/to-phone" -Headers @{
    "Origin" = $pageOrigin
    "Access-Control-Request-Method" = "POST"
    "Access-Control-Request-Headers" = "content-type"
  }
  Assert-Value $pagePreflightNoAuth.Status 204 "Weak page preflight status"
  Assert-Value $pagePreflightNoAuth.Headers["Access-Control-Allow-Origin"] $null "Weak page preflight ACAO"
  Write-Host "Page-origin preflight without Authorization: no CORS OK"

  $pageRegister = Send-Http -Method "POST" -Path "/v1/extension/register" -Headers @{
    "Origin" = $pageOrigin
    "X-LanLink-Extension-Id" = $zenId
  } -Body '{"v":1}'
  Assert-Value $pageRegister.Status 403 "Page-origin register status"
  Assert-Value $pageRegister.Headers["Access-Control-Allow-Origin"] $null "Page-origin register ACAO"
  Write-Host "Page-origin register: rejected without ACAO OK"

  $badMoz = Send-Http -Method "OPTIONS" -Path "/v1/extension/register" -Headers @{
    "Origin" = "moz-extension://not-a-valid-uuid"
    "Access-Control-Request-Method" = "POST"
  }
  Assert-Value $badMoz.Status 204 "Invalid moz preflight status"
  Assert-Value $badMoz.Headers["Access-Control-Allow-Origin"] $null "Invalid moz preflight ACAO"
  Write-Host "Invalid moz UUID: no CORS OK"

  $badId = Send-Http -Method "POST" -Path "/v1/extension/register" -Headers @{
    "Origin" = $chromeOrigin
    "X-LanLink-Extension-Id" = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  } -Body '{"v":1}'
  Assert-Value $badId.Status 403 "Unknown extension ID status"
  Write-Host "Unknown extension ID: 403 OK"

  Write-Host "SMOKE OK"
} catch {
  Write-Host "SMOKE FAILED: $($_.Exception.Message)"
  if (Test-Path $logPath) {
    Write-Host "--- lanlink.log (tail) ---"
    Get-Content $logPath -Tail 30
  }
  throw
} finally {
  if ($process -and -not $process.HasExited) {
    Stop-Process -Id $process.Id -Force
  }
  Start-Sleep -Milliseconds 300
  Remove-Item -Recurse -Force $tempAppData -ErrorAction SilentlyContinue
}
