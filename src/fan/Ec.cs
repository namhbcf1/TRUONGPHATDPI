using System;
using System.Threading;
using System.Runtime.InteropServices;
using System.IO;
using System.Diagnostics;
using System.Collections.Generic;
using System.Text.Json;
using Microsoft.Win32;

class Ec:IDisposable{
 const string dll=@"C:\Program Files\PawnIO\PawnIOLib.dll";
 [DllImport(dll)]static extern int pawnio_open(out IntPtr h);
 [DllImport(dll)]static extern int pawnio_load(IntPtr h,byte[] b,ulong n);
 [DllImport(dll)]static extern int pawnio_execute(IntPtr h,string fn,long[] input,ulong n,[Out]long[] output,ulong m,out ulong count);
 [DllImport(dll)]static extern int pawnio_close(IntPtr h);

 IntPtr h;
 Mutex gate=new Mutex(false,@"Global\Access_EC");
 static readonly int[] known13Q1Stock={0,40,50,70,90,100},known13Q1Temps={50,60,70,80,90,95};

 static readonly Dictionary<string,string> MsiModels=new Dictionary<string,string>(StringComparer.OrdinalIgnoreCase){
  {"13Q1","MSI Prestige 13 Evo"},
  {"14F1","MSI Modern 14"},
  {"14M1","MSI Prestige 14"},
  {"1563","MSI Modern 15"},
  {"15B1","MSI Modern 15"},
  {"1582","MSI Katana GF66"},
  {"1584","MSI Katana 15"},
  {"1585","MSI Thin / Sword 15"},
  {"15K1","MSI Cyborg 15"},
  {"15H1","MSI Sword 16"},
  {"1542","MSI Pulse / Crosshair"},
  {"15M2","MSI Vector / Raider"},
  {"16R6","MSI GF63 Thin"},
  {"16R8","MSI Thin 15"},
  {"16S6","MSI Stealth 16"},
  {"17L1","MSI Katana GF76 / 17"},
  {"17K4","MSI Raider / Stealth 17"},
 };

 public static string RegBios(string name){
  try{return ((string)Registry.GetValue(@"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\BIOS",name,"")??"").Trim();}
  catch{return "";}
 }
 public static string BoardName(){return RegBios("BaseBoardProduct");}
 public static string VendorName(){return RegBios("SystemManufacturer");}
 public static string ProductName(){return RegBios("SystemProductName");}
 public static bool IsMsiBoard(){
  var b=BoardName();var v=VendorName();
  return b.StartsWith("MS-",StringComparison.OrdinalIgnoreCase)
   || v.IndexOf("Micro-Star",StringComparison.OrdinalIgnoreCase)>=0
   || v.Equals("MSI",StringComparison.OrdinalIgnoreCase);
 }
 public static bool Board(){return BoardName()=="MS-13Q1";}
 public static bool PawnIoPresent(){return File.Exists(dll);}

 public Ec(){
  byte[] b=File.ReadAllBytes(Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"LpcACPIEC.bin"));
  Marshal.ThrowExceptionForHR(pawnio_open(out h));
  Marshal.ThrowExceptionForHR(pawnio_load(h,b,(ulong)b.Length));
 }
 public void Dispose(){
  if(h!=IntPtr.Zero){try{pawnio_close(h);}catch{} h=IntPtr.Zero;}
  gate.Dispose();
 }

 long Port(int p,int v=-1){
  ulong n;long[] result=new long[1];bool read=v<0;
  Marshal.ThrowExceptionForHR(pawnio_execute(h,read?"ioctl_pio_read":"ioctl_pio_write",new long[]{p,v},read?1UL:2UL,result,read?1UL:0UL,out n));
  if(read&&n!=1)throw new IOException("IO");
  return result[0];
 }
 void Wait(int mask,int expected){
  var t=Stopwatch.StartNew();
  while((Port(0x66)&mask)!=expected){
   if(t.ElapsedMilliseconds>120)throw new TimeoutException("EC busy");
   Thread.SpinWait(60);
  }
 }
 void Lock(){try{if(!gate.WaitOne(1500))throw new TimeoutException("EC lock");}catch(AbandonedMutexException){}}
 int R(int addr){Wait(3,0);Port(0x66,0x80);Wait(2,0);Port(0x62,addr);Wait(1,1);return (int)Port(0x62);}
 public int Read(int addr){
  for(int i=0;;i++){
   Thread.Sleep(16);Lock();
   try{return R(addr);}
   catch(TimeoutException){if(i>=2)throw;Thread.Sleep(70);}
   finally{gate.ReleaseMutex();}
  }
 }
 public string Firmware(){
  string f="";
  for(int i=0;i<12;i++){
   int ch=Read(160+i);
   f+=(ch>=32&&ch<127)?(char)ch:'?';
  }
  return f;
 }

 bool ok;
 int modeReg=0xd4;
 int modeExpected=13;
 int boostReg=0x98;
 int boostBase=6;
 public string FirmwareId="";
 public string ProfileName="";
 public bool DualFan;
 int[] stockCpu=new int[6];
 int[] expectedCpu=new int[6];
 int[] stockGpu=new int[6];
 int[] expectedGpu=new int[6];
 public int CpuFloor;
 public int GpuFloor;
 public int Floor{get{return Math.Max(CpuFloor,GpuFloor);}}
 bool ownsBoost;

 static bool ValidCurve(int[] t,int[] s){
  for(int i=0;i<6;i++){
   if(t[i]<20||t[i]>105||s[i]<0||s[i]>100)return false;
   if(i>0&&(t[i]<t[i-1]||s[i]<s[i-1]))return false;
  }
  return s[5]>=60;
 }

 public bool Check(){
  string board=BoardName();
  string fw=Firmware();
  FirmwareId=fw;
  if(!board.StartsWith("MS-",StringComparison.OrdinalIgnoreCase)||fw.Length<8)return false;
  string code=board.Substring(3);
  if(code.Length<4||!fw.StartsWith(code.Substring(0,4),StringComparison.OrdinalIgnoreCase)||!fw.Contains("EMS"))return false;

  if(board=="MS-13Q1"&&fw=="13Q1EMS1.301"){
   if(Read(0xd4)!=13||Read(0x98)!=6)return false;
   for(int i=0;i<6;i++)if(Read(0x6a+i)!=known13Q1Temps[i]||Read(0x72+i)!=known13Q1Stock[i])return false;
   modeReg=0xd4;modeExpected=13;boostReg=0x98;boostBase=6;
   stockCpu=(int[])known13Q1Stock.Clone();
   expectedCpu=(int[])known13Q1Stock.Clone();
   DualFan=false;
   ProfileName="MSI Prestige 13 (MS-13Q1)";
   return ok=true;
  }

  int remoteModeReg=-1,remoteBoostReg=-1,remoteDual=-1;
  string remoteLabel="";
  try{
   string pf=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"TRUONGPHATTOOL","fan-profiles.json");
   if(File.Exists(pf)){
    using(var doc=JsonDocument.Parse(File.ReadAllText(pf))){
     JsonElement arr;
     if(doc.RootElement.TryGetProperty("profiles",out arr)&&arr.ValueKind==JsonValueKind.Array){
      foreach(var item in arr.EnumerateArray()){
       JsonElement vb,vf,vm,vbr,vd,vl;
       string rb=item.TryGetProperty("board",out vb)?vb.GetString()??"":"";
       string rfw=item.TryGetProperty("fw_prefix",out vf)?vf.GetString()??"":"";
       if(rb.Equals(board,StringComparison.OrdinalIgnoreCase)&&!string.IsNullOrEmpty(rfw)&&fw.StartsWith(rfw,StringComparison.OrdinalIgnoreCase)){
        if(item.TryGetProperty("mode_reg",out vm))remoteModeReg=vm.GetInt32();
        if(item.TryGetProperty("boost_reg",out vbr))remoteBoostReg=vbr.GetInt32();
        if(item.TryGetProperty("dual_fan",out vd))remoteDual=vd.GetInt32();
        if(item.TryGetProperty("label",out vl))remoteLabel=vl.GetString()??"";
        break;
       }
      }
     }
    }
   }
  }catch{}

  int mD4=Read(remoteModeReg>0?remoteModeReg:0xd4),mF4=Read(0xf4);
  if(remoteModeReg>0&&(mD4==13||mD4==12||mD4==0x8d||mD4==0x8c)){modeReg=remoteModeReg;modeExpected=mD4;}
  else if(mD4==13||mD4==12||mD4==0x8d||mD4==0x8c){modeReg=0xd4;modeExpected=mD4;}
  else if(mF4==13||mF4==12){modeReg=0xf4;modeExpected=mF4;}
  else return false;

  int bReg=remoteBoostReg>0?remoteBoostReg:0x98;
  int b98=Read(bReg);
  if((b98&0x80)!=0||(b98&0x7f)>0x3f)return false;
  boostReg=bReg;boostBase=b98;

  int cpuT=Read(0x68);
  if(cpuT<10||cpuT>105)return false;
  int[] tc=new int[6],sc=new int[6];
  for(int i=0;i<6;i++){tc[i]=Read(0x6a+i);sc[i]=Read(0x72+i);}
  if(!ValidCurve(tc,sc))return false;
  stockCpu=sc;
  expectedCpu=(int[])sc.Clone();

  int[] tg=new int[6],sg=new int[6];
  for(int i=0;i<6;i++){tg[i]=Read(0x82+i);sg[i]=Read(0x8a+i);}
  int gpuDuty=Read(0x89);
  if((remoteDual!=0)&&ValidCurve(tg,sg)&&gpuDuty>=0&&gpuDuty<=150){
   stockGpu=sg;
   expectedGpu=(int[])sg.Clone();
   DualFan=true;
  }else{
   DualFan=false;
  }
  string friendly=!string.IsNullOrEmpty(remoteLabel)?remoteLabel:"";
  if(string.IsNullOrEmpty(friendly)&&!MsiModels.TryGetValue(code.Substring(0,4),out friendly))friendly="MSI "+board;
  ProfileName=friendly+(DualFan?" (2 quạt EC)":" (1 quạt EC)");
  return ok=true;
 }

 public int TachAt(int hiAddr,int loAddr){
  try{
   int hi=Read(hiAddr),lo=Read(loAddr);
   if(hi!=Read(hiAddr))return -1;
   int raw=hi*256+lo;
   if(raw<40||raw>960)return -1;
   return (480000+raw/2)/raw;
  }catch{return -1;}
 }
 public int Tach(){return TachAt(0xc8,0xc9);}
 public int TachGpu(){return DualFan?TachAt(0xca,0xcb):-1;}

 public bool BoostActive(){return (Read(boostReg)&0x80)!=0;}
 void Boost(bool on){
  if(!ok||(!ownsBoost&&!on))return;
  int old=Read(boostReg);
  int next=on?(boostBase|0x80):(boostBase&0x7f);
  if(old==next&&(!on||ownsBoost)){ownsBoost=on;return;}
  if(old!=(on?(boostBase&0x7f):(boostBase|0x80)))throw new IOException("Cooler Boost: mode changed");
  Lock();
  try{
   if(Read(boostReg)!=old)throw new IOException("Cooler Boost: unstable read");
   Wait(3,0);Port(0x66,0x81);Wait(2,0);Port(0x62,boostReg);Wait(2,0);
   if(on)ownsBoost=true;
   Port(0x62,next);Wait(2,0);
  }finally{gate.ReleaseMutex();}
  if(Read(boostReg)!=next)throw new IOException("Cooler Boost: no confirmation");
  ownsBoost=on;
 }

 void WriteCurve(int baseAddr,int[] stock,int[] expected,int curFloor,int floor){
  for(int k=0;k<5;k++){
   int i=floor>curFloor?4-k:k;
   int a=baseAddr+i,v=Math.Max(stock[i],floor);
   if(expected[i]==v&&(floor==0||Read(a)==v))continue;
   int old=Read(a);
   if(old==v){expected[i]=v;continue;}
   if(old!=expected[i])throw new IOException("External fan change");
   Thread.Sleep(20);Lock();
   try{
    if(Read(a)!=old)throw new IOException("Unstable fan read");
    Wait(3,0);Port(0x66,0x81);Wait(2,0);Port(0x62,a);Wait(2,0);expected[i]=v;Port(0x62,v);Wait(2,0);
   }finally{gate.ReleaseMutex();}
   if(Read(a)!=v){if(Read(a)==old)expected[i]=old;throw new IOException("Fan write not confirmed");}
  }
 }

 public void Apply(int floor){ApplyChannel(false,floor);}
 public void ApplyChannel(bool isGpu,int floor){
  if(!ok||floor<0||floor>100||(floor!=0&&floor<40))throw new IOException("Invalid fan profile");
  if(isGpu&&!DualFan)throw new IOException("No GPU EC fan");
  int otherFloor=isGpu?CpuFloor:GpuFloor;
  bool needBoost=floor==100||otherFloor==100;
  if(!needBoost)Boost(false);
  int expectedBoost=ownsBoost?(boostBase|0x80):boostBase;
  if(floor!=0&&(Read(modeReg)!=modeExpected||Read(boostReg)!=expectedBoost))throw new IOException("Fan mode changed");
  if(isGpu){
   WriteCurve(0x8a,stockGpu,expectedGpu,GpuFloor,floor);
   GpuFloor=floor;
  }else{
   WriteCurve(0x72,stockCpu,expectedCpu,CpuFloor,floor);
   CpuFloor=floor;
  }
  if(needBoost)Boost(true);
 }

 public void Restore(){
  for(int n=0;;n++){
   try{
    if(DualFan)ApplyChannel(true,0);
    ApplyChannel(false,0);
    return;
   }catch{
    if(n>=3)throw;
    Thread.Sleep(150);
   }
  }
 }
}
