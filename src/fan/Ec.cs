using System;
using System.Threading;
using System.Runtime.InteropServices;
using System.IO;
using System.Diagnostics;
using System.Text;
class Ec:IDisposable{
 const string dll=@"C:\Program Files\PawnIO\PawnIOLib.dll";
 [DllImport(dll)]static extern int pawnio_open(out IntPtr h);
 [DllImport(dll)]static extern int pawnio_load(IntPtr h,byte[] b,ulong n);
 [DllImport(dll)]static extern int pawnio_execute(IntPtr h,string fn,long[] input,ulong n,[Out]long[] output,ulong m,out ulong count);
 [DllImport(dll)]static extern int pawnio_close(IntPtr h);
 IntPtr h;
 Mutex gate=new Mutex(false,@"Global\Access_EC");
 public Ec(){
 byte[] b=File.ReadAllBytes(Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"LpcACPIEC.bin"));
 Marshal.ThrowExceptionForHR(pawnio_open(out h));Marshal.ThrowExceptionForHR(pawnio_load(h,b,(ulong)b.Length));
 }
 public void Dispose(){pawnio_close(h);gate.Dispose();}
 long Port(int p,int v=-1){ulong n;long[] result=new long[1];bool read=v<0;
 Marshal.ThrowExceptionForHR(pawnio_execute(h,read?"ioctl_pio_read":"ioctl_pio_write",new long[]{p,v},read?1UL:2UL,result,read?1UL:0UL,out n));
 if(read&&n!=1)throw new IOException("IO");return result[0];}
 void Wait(int mask,int expected){var t=Stopwatch.StartNew();while((Port(0x66)&mask)!=expected){if(t.ElapsedMilliseconds>120)throw new TimeoutException("EC busy");Thread.SpinWait(60);}}
 void Lock(){try{if(!gate.WaitOne(1500))throw new TimeoutException("EC lock");}catch(AbandonedMutexException){}}
 int R(int addr){Wait(3,0);Port(0x66,0x80);Wait(2,0);Port(0x62,addr);Wait(1,1);return (int)Port(0x62);}
 public int Read(int addr){for(int i=0;;i++){Thread.Sleep(16);Lock();try{return R(addr);}catch(TimeoutException){if(i>=2)throw;Thread.Sleep(70);}finally{gate.ReleaseMutex();}}}
 public string Firmware(){string f="";for(int i=0;i<12;i++)f+=(char)Read(160+i);return f;}
 static readonly int[] stock={0,40,50,70,90,100},temps={50,60,70,80,90,95};
 public static bool Board(){return (string)Microsoft.Win32.Registry.GetValue(@"HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\BIOS","BaseBoardProduct","")=="MS-13Q1";}
 bool ok;
 public bool Check(){
 if(!Board()||Firmware()!="13Q1EMS1.301"||Read(0xd4)!=13||Read(0x98)!=6)return false;
 for(int i=0;i<6;i++)if(Read(0x6a+i)!=temps[i]||Read(0x72+i)!=stock[i])return false;
 return ok=true;}
 int[] expected=(int[])stock.Clone();
 public int Floor;
 // Count between tachometer pulses, big-endian. Reject torn reads and invalid sentinels.
 public int Tach(){
 try{
 int hi=Read(0xc8),lo=Read(0xc9);
 if(hi!=Read(0xc8))return -1;
 int raw=hi*256+lo;
 if(raw<40||raw>960)return -1;
 return (480000+raw/2)/raw;
 }catch(Exception){return -1;}
 }
 bool ownsBoost;
 public bool BoostActive(){return Read(0x98)==0x86;}
 void Boost(bool on){
 if(!ok||(!ownsBoost&&!on))return;
 int old=Read(0x98),next=on?0x86:6;
 if(old==next&&(!on||ownsBoost)){ownsBoost=on;return;}
 if(old!=(on?6:0x86))throw new IOException("Cooler Boost: mode changed");
 Lock();
 try{
 if(Read(0x98)!=old)throw new IOException("Cooler Boost: unstable read");
 Wait(3,0);Port(0x66,0x81);Wait(2,0);Port(0x62,0x98);Wait(2,0);
 if(on)ownsBoost=true;
 Port(0x62,next);Wait(2,0);
 }finally{gate.ReleaseMutex();}
 if(Read(0x98)!=next)throw new IOException("Cooler Boost: no confirmation");
 ownsBoost=on;
 }
 public void Apply(int floor){
 if(!ok||floor<0||floor>100||(floor!=0&&floor<40))throw new IOException("Invalid fan profile");
 if(floor!=100)Boost(false);
 if(floor!=0&&(Read(0xd4)!=13||Read(0x98)!=(ownsBoost?0x86:6)))throw new IOException("Fan mode changed");
 for(int k=0;k<5;k++){
 int i=floor>Floor?4-k:k;
 int a=0x72+i,v=Math.Max(stock[i],floor);
 if(expected[i]==v && (floor==0||Read(a)==v))continue;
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
 if(floor==100)Boost(true);
 Floor=floor;
 }
 public void Restore(){for(int n=0;;n++){try{Apply(0);return;}catch{if(n>=3)throw;Thread.Sleep(150);}}}
#if TEST
 static void Main(){using(var e=new Ec()){
 if(!e.Check())throw new IOException("Mismatch");
 Console.WriteLine("Before "+e.Read(0x71));
 try{e.Apply(80);for(int j=0;j<10;j++){Thread.Sleep(2000);Console.WriteLine("duty "+e.Read(0x71)+" temp "+e.Read(0x68));}}
 finally{e.Restore();Console.WriteLine("restored "+e.Check());}
 }}
#endif
#if PROBE
 static void Main(){using(var e=new Ec()){Console.WriteLine(e.Firmware());foreach(int i in new[]{0x68,0x6a,0x6b,0x6c,0x6d,0x6e,0x6f,0x71,0x72,0x73,0x74,0x75,0x76,0x77,0x98,0xca,0xcb,0xcc,0xcd,0xd4})Console.Write("{0:X2}={1} ",i,e.Read(i));}}
#endif
}
