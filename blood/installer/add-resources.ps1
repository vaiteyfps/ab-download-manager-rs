# Puts the icon, the version and the manifest into a program that `blood build` made, which cannot do that itself.
param([Parameter(Mandatory)][string]$Program, [Parameter(Mandatory)][string]$Version, [Parameter(Mandatory)][string]$Name, [Parameter(Mandatory)][string]$Work)
$ErrorActionPreference = "Stop"
$rc = (Get-Command llvm-rc.exe -ErrorAction SilentlyContinue).Source
if (-not $rc) { $rc = Join-Path $env:ProgramFiles "LLVM\bin\llvm-rc.exe" }
$path = { param($file) (Join-Path $PSScriptRoot $file).Replace("\", "\\") }
$numbers = ($Version -replace "[-+].*$", "").Replace(".", ",") + ",0"
$script = Join-Path $Work "app.rc"
@"
1 ICON "$(& $path 'app.ico')"
1 24 "$(& $path 'app.manifest')"
1 VERSIONINFO
FILEVERSION $numbers
PRODUCTVERSION $numbers
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "000004b0"
    BEGIN
      VALUE "CompanyName", "abdm-blood"
      VALUE "FileDescription", "$Name"
      VALUE "FileVersion", "$Version"
      VALUE "ProductName", "$Name"
      VALUE "ProductVersion", "$Version"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0, 1200
  END
END
"@ | Set-Content -Encoding ASCII $script
$resources = Join-Path $Work "app.res"
& $rc /FO $resources $script
if ($LASTEXITCODE) { throw "llvm-rc failed" }

Add-Type -TypeDefinition @"
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
public static class Resources {
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr BeginUpdateResourceW(string file, bool delete);
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool UpdateResourceW(IntPtr to, IntPtr type, IntPtr name, ushort language, byte[] data, int size);
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool EndUpdateResourceW(IntPtr to, bool discard);
    // A .res file is a row of entries: sizes, type, name, sixteen bytes more, and the data. All types and names here are numbers.
    static IntPtr Number(byte[] all, int at) {
        if (BitConverter.ToUInt16(all, at) != 0xFFFF) throw new InvalidDataException("a name that is not a number");
        return (IntPtr)BitConverter.ToUInt16(all, at + 2);
    }
    public static int Add(string res, string program) {
        byte[] all = File.ReadAllBytes(res);
        IntPtr to = BeginUpdateResourceW(program, false);
        if (to == IntPtr.Zero) throw new Win32Exception();
        int count = 0;
        for (int at = 0; at + 32 <= all.Length;) {
            int size = BitConverter.ToInt32(all, at), header = BitConverter.ToInt32(all, at + 4);
            IntPtr type = Number(all, at + 8), name = Number(all, at + 12);
            if (type != IntPtr.Zero) {
                byte[] data = new byte[size];
                Array.Copy(all, at + header, data, 0, size);
                if (!UpdateResourceW(to, type, name, BitConverter.ToUInt16(all, at + 22), data, size)) throw new Win32Exception();
                count++;
            }
            at += (header + size + 3) & ~3;
        }
        if (!EndUpdateResourceW(to, false)) throw new Win32Exception();
        return count;
    }
}
"@
$count = [Resources]::Add($resources, $Program)
if ($count -lt 4) { throw "only $count resources were added" }
