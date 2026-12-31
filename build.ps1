# Makes a new Dictate.exe from src and puts the icon on it. Quits a running Dictate first and starts the new one.
# -Clean deletes the build folder ($Target) afterwards.
param($Target = "$env:TEMP\dictate-release", $Source = $PSScriptRoot, $Out = "$PSScriptRoot\Dictate.exe", [switch]$Clean)
$ErrorActionPreference = 'Stop'
cargo build --release --manifest-path "$Source\Cargo.toml" --target-dir $Target
if ($LASTEXITCODE) { throw 'build failed' }
$exe = "$Target\release\stamped.exe"
Copy-Item "$Target\release\dictate.exe" $exe -Force
Add-Type -Namespace Win -Name Res -MemberDefinition @'
[DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] public static extern IntPtr BeginUpdateResource(string file, bool clear);
[DllImport("kernel32.dll", SetLastError=true)] public static extern bool UpdateResource(IntPtr h, IntPtr type, IntPtr name, ushort lang, byte[] data, int size);
[DllImport("kernel32.dll", SetLastError=true)] public static extern bool EndUpdateResource(IntPtr h, bool discard);
'@
$ico = [IO.File]::ReadAllBytes("$Source\dictate.ico")
$count = [BitConverter]::ToUInt16($ico, 4)
$h = [Win.Res]::BeginUpdateResource($exe, $false)
if ($h -eq [IntPtr]::Zero) { throw 'cannot open the exe' }
$group = [Collections.Generic.List[byte]]::new([byte[]]$ico[0..5])
for ($i = 0; $i -lt $count; $i++) {
    $e = 6 + 16 * $i
    $size = [BitConverter]::ToInt32($ico, $e + 8); $at = [BitConverter]::ToInt32($ico, $e + 12)
    if (-not [Win.Res]::UpdateResource($h, 3, $i + 1, 0, [byte[]]$ico[$at..($at + $size - 1)], $size)) { throw 'icon failed' }
    # Same entry as in the .ico file, but ending in the image's number.
    $group.AddRange([byte[]]($ico[$e..($e + 11)] + [BitConverter]::GetBytes([uint16]($i + 1))))
}
if (-not [Win.Res]::UpdateResource($h, 14, 1, 0, $group.ToArray(), $group.Count)) { throw 'icon list failed' }
if (-not [Win.Res]::EndUpdateResource($h, $false)) { throw 'saving the icon failed' }
Get-Process Dictate -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300
Copy-Item $exe $Out -Force
Start-Process $Out
if ($Clean) {
    if ([string]::IsNullOrWhiteSpace($Target)) { throw 'Refusing to clean empty Target' }
    $t = [IO.Path]::GetFullPath($Target).TrimEnd('\')
    $root = [IO.Path]::GetPathRoot($t).TrimEnd('\')
    $tmp = [IO.Path]::GetFullPath($env:TEMP).TrimEnd('\')
    $s = [IO.Path]::GetFullPath($Source).TrimEnd('\')
    $o = [IO.Path]::GetFullPath($Out).TrimEnd('\')
    $unsafe = ($t -ieq $root) -or ($t -ieq $tmp) -or ($s -ieq $t) -or $s.StartsWith("$t\", [StringComparison]::OrdinalIgnoreCase) -or ($o -ieq $t) -or $o.StartsWith("$t\", [StringComparison]::OrdinalIgnoreCase)
    if ($unsafe) { throw "Refusing to clean unsafe Target path: $t" }
    Remove-Item $t -Recurse -Force -ErrorAction SilentlyContinue
}
"Built $Out"
