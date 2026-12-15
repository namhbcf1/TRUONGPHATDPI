using System;
using System.Linq;
using System.Collections.Generic;
using System.Collections.Concurrent;
using System.Globalization;
using System.Management;
using System.Threading;
using LibreHardwareMonitor.Hardware;

class Bridge {
 static Computer pc=new Computer{IsCpuEnabled=true,IsGpuEnabled=true,IsMotherboardEnabled=true,IsMemoryEnabled=true};
 static List<IHardware> hw=new List<IHardware>();
 static ConcurrentQueue<string> input=new ConcurrentQueue<string>();
 static Dictionary<ISensor,int> manual=new Dictionary<ISensor,int>();
 static volatile bool quit;

 static void Add(IHardware h){hw.Add(h);foreach(var sub in h.SubHardware)Add(sub);}
 static int Temp(IHardware h){
  var devices=h.HardwareType.ToString().StartsWith("Gpu")?new[]{h}.AsEnumerable():hw.Where(x=>x.HardwareType==HardwareType.Cpu);
  return (int)Math.Ceiling(devices.SelectMany(x=>x.Sensors).Where(x=>x.SensorType==SensorType.Temperature&&x.Value.HasValue).Select(x=>x.Value.Value).DefaultIfEmpty(0).Max());
 }
 static void Reset(ISensor s){try{s.Control.SetDefault();manual.Remove(s);}catch{try{Console.WriteLine("ERR Auto failed: "+s.Name);}catch{}}}
 static int wmiManual=0;
 static string wmiKind="";
 static bool InitWmi(string vendor){
  try{
   if(vendor.IndexOf("ASUS",StringComparison.OrdinalIgnoreCase)>=0){
    using(var s=new ManagementObjectSearcher(@"root\wmi","SELECT * FROM AsusAtkWmi_WMNB")){
     foreach(ManagementObject o in s.Get()){wmiKind="asus";return true;}
    }
   }else if(vendor.IndexOf("Lenovo",StringComparison.OrdinalIgnoreCase)>=0){
    using(var s=new ManagementObjectSearcher(@"root\wmi","SELECT * FROM LENOVO_GAMEZONE_DATA")){
     foreach(ManagementObject o in s.Get()){wmiKind="lenovo";return true;}
    }
   }
  }catch{}
  return false;
 }
 static bool SetWmi(int pct){
  try{
   if(wmiKind=="asus"){
    uint mode=(uint)(pct==0?0:(pct<=50?2:1));
    using(var s=new ManagementObjectSearcher(@"root\wmi","SELECT * FROM AsusAtkWmi_WMNB")){
     foreach(ManagementObject o in s.Get()){
      bool ok=false;
      uint[] ids=new uint[]{0x00120075u,0x0012007Fu};
      foreach(uint devId in ids){
       var p=o.GetMethodParameters("DEVS");
       p["Device_ID"]=devId;p["Control_status"]=mode;
       using(var response=o.InvokeMethod("DEVS",p,null)){
        if(response!=null&&Convert.ToInt32(response["result"])==1){ok=true;break;}
       }
      }
      if(!ok)
       throw new InvalidOperationException("ASUS từ chối chế độ hiệu năng. Kiểm tra nguồn AC và ASUS System Control Interface.");
      wmiManual=pct;return true;
     }
    }
   }else if(wmiKind=="lenovo"){
    uint mode=(uint)(pct==0?2:(pct<=50?1:3));
    using(var s=new ManagementObjectSearcher(@"root\wmi","SELECT * FROM LENOVO_GAMEZONE_DATA")){
     foreach(ManagementObject o in s.Get()){
      var p=o.GetMethodParameters("SetSmartFanMode");
      p["Data"]=mode;
      o.InvokeMethod("SetSmartFanMode",p,null);
      wmiManual=pct;return true;
     }
    }
   }
  }catch(Exception e){Console.WriteLine("ERR WMI: "+Clean(e.Message));return false;}
  Console.WriteLine("ERR WMI: Không tìm thấy bộ điều khiển "+wmiKind);
  return false;
 }
 static string Clean(string s){return (s??"").Replace('\t',' ').Replace('\r',' ').Replace('\n',' ').Trim();}
 static string Fmt(float? v){return v.HasValue&&!float.IsNaN(v.Value)&&!float.IsInfinity(v.Value)?v.Value.ToString("0.0",CultureInfo.InvariantCulture):"";}

 static float? ReadAcpiTemp(){
  try{
   double best=0;bool any=false;
   using(var s=new ManagementObjectSearcher(@"root\wmi","SELECT CurrentTemperature FROM MSAcpi_ThermalZoneTemperature")){
    foreach(ManagementObject o in s.Get()){
     var raw=o["CurrentTemperature"];
     if(raw==null)continue;
     double c=Convert.ToDouble(raw,CultureInfo.InvariantCulture)/10.0-273.15;
     if(c>=15.0&&c<=115.0&&(!any||c>best)){best=c;any=true;}
    }
   }
   return any?(float?)((float)best):null;
  }catch{return null;}
 }

 static int GpuScore(IHardware g){
  bool isDiscrete=g.HardwareType==HardwareType.GpuNvidia||g.HardwareType==HardwareType.GpuAmd;
  var gl=g.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Load&&s.Name.Contains("Core")&&s.Value.HasValue)
   ??g.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Load&&s.Value.HasValue);
  var gt=g.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Temperature&&s.Name.Contains("Core")&&s.Value.HasValue&&s.Value.Value>0)
   ??g.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Temperature&&s.Value.HasValue&&s.Value.Value>0);
  float load=gl!=null?gl.Value.Value:0f;
  bool active=load>5f;
  bool awake=(isDiscrete&&load>2f)||(gt!=null&&gt.Value.Value>0f);
  int score=0;
  if(active)score+=1000+(int)Math.Min(load,100f);
  if(isDiscrete&&awake)score+=500;
  else if(awake)score+=200;
  if(isDiscrete)score+=10;
  return score;
 }

 static void EmitSensors(){
  var cpu=hw.FirstOrDefault(x=>x.HardwareType==HardwareType.Cpu);
  float? cpuTemp=null;
  float? cpuGpuPower=null;
  if(cpu!=null){
   var ct=cpu.Sensors.Where(s=>s.SensorType==SensorType.Temperature&&s.Value.HasValue&&s.Value.Value>0)
    .OrderByDescending(s=>s.Name.Contains("Package")||s.Name.Contains("Tctl")||s.Name.Contains("Tdie")?3:(s.Name.Contains("Core Max")?2:(s.Name.Contains("Average")?1:0)))
    .FirstOrDefault();
   if(ct!=null)cpuTemp=ct.Value;
   var cl=cpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Load&&s.Name.Equals("CPU Total",StringComparison.OrdinalIgnoreCase)&&s.Value.HasValue);
   var cp=cpu.Sensors.Where(s=>s.SensorType==SensorType.Power&&s.Value.HasValue&&!s.Name.Contains("DRAM")&&!s.Name.Contains("GPU")&&!s.Name.Contains("GT"))
    .OrderByDescending(s=>s.Name.Contains("Package")?3:(s.Name.Contains("SMU")?2:(s.Name.Contains("Cores")?1:0)))
    .FirstOrDefault();
   var gpFromCpu=cpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Power&&s.Value.HasValue&&(s.Name.IndexOf("GPU",StringComparison.OrdinalIgnoreCase)>=0||s.Name.IndexOf("Graphics",StringComparison.OrdinalIgnoreCase)>=0||s.Name.IndexOf("GT",StringComparison.OrdinalIgnoreCase)>=0));
   var dramPower=cpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Power&&s.Value.HasValue&&s.Value.Value>0&&(s.Name.IndexOf("DRAM",StringComparison.OrdinalIgnoreCase)>=0||s.Name.IndexOf("Memory",StringComparison.OrdinalIgnoreCase)>=0));
   if(gpFromCpu!=null)cpuGpuPower=gpFromCpu.Value;
   if(cl!=null)Console.WriteLine("SENS\tcpu_load\t"+Fmt(cl.Value));
   if(cp!=null)Console.WriteLine("SENS\tcpu_power\t"+Fmt(cp.Value));
   if(dramPower!=null)Console.WriteLine("SENS\tram_power\t"+Fmt(dramPower.Value));
  }
  if(!cpuTemp.HasValue){
   var mbCpuTemp=hw.Where(x=>x.HardwareType==HardwareType.Motherboard||x.HardwareType==HardwareType.SuperIO)
    .SelectMany(x=>x.Sensors)
    .FirstOrDefault(s=>s.SensorType==SensorType.Temperature&&s.Value.HasValue&&s.Value.Value>0&&s.Value.Value<120&&s.Name.IndexOf("CPU",StringComparison.OrdinalIgnoreCase)>=0);
   if(mbCpuTemp!=null)cpuTemp=mbCpuTemp.Value;
  }
  if(!cpuTemp.HasValue)cpuTemp=ReadAcpiTemp();
  if(cpuTemp.HasValue)Console.WriteLine("SENS\tcpu_temp\t"+Fmt(cpuTemp));

  var gpu=hw.Where(x=>x.HardwareType.ToString().StartsWith("Gpu"))
   .OrderByDescending(x=>GpuScore(x))
   .FirstOrDefault();
  if(gpu!=null){
   Console.WriteLine("SENS\tgpu_name\t"+Clean(gpu.Name));
   var gt=gpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Temperature&&s.Name.Contains("Core")&&s.Value.HasValue&&s.Value.Value>0)
    ??gpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Temperature&&s.Value.HasValue&&s.Value.Value>0);
   var gl=gpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Load&&s.Name.Contains("Core")&&s.Value.HasValue)
    ??gpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Load&&s.Value.HasValue);
   var gp=gpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Power&&s.Value.HasValue&&s.Value.Value>0);
   var gf=gpu.Sensors.FirstOrDefault(s=>s.SensorType==SensorType.Control&&s.Value.HasValue);
   float? gpuPowerVal=gp!=null?gp.Value:cpuGpuPower;
   if(gt!=null)Console.WriteLine("SENS\tgpu_temp\t"+Fmt(gt.Value));
   if(gl!=null)Console.WriteLine("SENS\tgpu_load\t"+Fmt(gl.Value));
   if(gpuPowerVal.HasValue)Console.WriteLine("SENS\tgpu_power\t"+Fmt(gpuPowerVal));
   if(gf!=null)Console.WriteLine("SENS\tgpu_fan\t"+Fmt(gf.Value));
  }
  var mem=hw.FirstOrDefault(x=>x.HardwareType==HardwareType.Memory);
  if(mem!=null){
   var mt=mem.Sensors.Where(s=>s.SensorType==SensorType.Temperature&&s.Value.HasValue).Select(s=>s.Value.Value).DefaultIfEmpty(0).Max();
   if(mt>0)Console.WriteLine("SENS\tram_temp\t"+Fmt(mt));
  }
 }

 static void Main(string[] args){
  Ec ec=null;Mutex session=null;
  string vendor=Clean(Ec.VendorName()),model=Clean(Ec.ProductName()),board=Clean(Ec.BoardName());
  string ecFw="",ecProfile="",ecStatus="readonly";
  Console.OutputEncoding=new System.Text.UTF8Encoding(false);
  try{
   if(Ec.IsMsiBoard()){
    if(!Ec.PawnIoPresent()){
     ecStatus="pawnio-missing";
     ecProfile=(string.IsNullOrEmpty(model)?board:model)+" (cần cài PawnIO)";
    }else{
     bool created;
     session=new Mutex(false,@"Global\FanDeckEC_"+board,out created);
     if(!created){Console.WriteLine("ERR FanDeck đang mở ở cửa sổ khác");return;}
     try{
      var device=new Ec();
      if(device.Check()){
       ec=device;
       ecFw=device.FirmwareId;
       ecProfile=device.ProfileName;
       ecStatus=device.DualFan?"msi-ec-dual":"msi-ec-single";
      }else{
       ecFw=device.FirmwareId;
       device.Dispose();
       ecStatus="readonly";
       ecProfile=board+" (chỉ đọc — EC "+ecFw+")"; // anti-ai-allow: precompiled in Bridge.exe; normalized in fan/mod.rs
      }
     }catch(Exception e){
      ecStatus="readonly";
      ecProfile=board+" (EC lỗi: "+Clean(e.Message)+")";
     }
    }
   }
   pc.Open();foreach(var h in pc.Hardware)Add(h);
   bool hasWmi=ec==null&&InitWmi(vendor);
   var reader=new Thread(()=>{string l;while((l=Console.ReadLine())!=null)input.Enqueue(l);quit=true;});reader.IsBackground=true;
   if(args.Length==0)reader.Start();
   var timer=System.Diagnostics.Stopwatch.StartNew();
   do{
    foreach(var h in hw)h.Update();
    var sensors=hw.SelectMany(h=>h.Sensors).Where(s=>s.SensorType==SensorType.Control&&s.Control!=null&&(s.Hardware.HardwareType==HardwareType.SuperIO||s.Hardware.HardwareType.ToString().StartsWith("Gpu"))&&s.Name.ToLowerInvariant().Contains("fan")&&!s.Name.ToLowerInvariant().Contains("pump")).ToArray();
    string cmd;
    while(input.TryDequeue(out cmd)){
     if(cmd=="PING"){timer.Restart();continue;}
     if(cmd=="QUIT"){quit=true;break;}
     var p=cmd.Split(' ');int v;
     if(ec!=null&&p.Length==2&&int.TryParse(p[1],out v)&&(p[0]=="/ec/fan"||p[0]=="/ec/cpu"||p[0]=="/ec/gpu")){
      try{
       bool isGpu=p[0]=="/ec/gpu";
       if(v==0){if(ec.DualFan)ec.ApplyChannel(isGpu,0);else ec.Restore();}
       else if(timer.ElapsedMilliseconds<6000&&!quit){
        if(ec.DualFan)ec.ApplyChannel(isGpu,v);else ec.Apply(v);
       }
      }catch(Exception e){try{ec.Restore();}catch{}Console.WriteLine("ERR "+e.Message);}
      continue;
     }
     if(hasWmi&&p.Length==2&&int.TryParse(p[1],out v)&&p[0]=="/wmi/"+wmiKind){
      if(v==0||(!quit&&timer.ElapsedMilliseconds<6000&&(v==50||v==100)))SetWmi(v);
      else Console.WriteLine("ERR WMI: Lệnh đã hết hạn hoặc sai chế độ");
      continue;
     }
     var s=sensors.FirstOrDefault(x=>x.Identifier.ToString()==p[0]);
     if(s==null||p.Length!=2||!int.TryParse(p[1],out v))continue;
     if(v==0){manual[s]=0;Reset(s);continue;}
     if(timer.ElapsedMilliseconds>6000||v<30||v>100||v<s.Control.MinSoftwareValue||v>s.Control.MaxSoftwareValue||Temp(s)<=0||Temp(s)>=80){Console.WriteLine("ERR Invalid temperature or duty");continue;}
     manual[s]=v;
     try{s.Control.SetSoftware(v);}catch{Reset(s);Console.WriteLine("ERR Write failed");}
    }
    foreach(var s in manual.Keys.ToArray())if(!sensors.Contains(s)||Temp(s)<=0||Temp(s)>=80||timer.ElapsedMilliseconds>6000)Reset(s);

    string mode=ec!=null?ecStatus:(sensors.Length>0?"lhm-pwm":(hasWmi?"wmi-"+wmiKind:ecStatus));
    string prof=!string.IsNullOrEmpty(ecProfile)?ecProfile:(sensors.Length>0?(string.IsNullOrEmpty(model)?board:model)+" (SuperIO / GPU PWM)":(hasWmi?(string.IsNullOrEmpty(model)?board:model)+" (WMI "+wmiKind.ToUpperInvariant()+")":(string.IsNullOrEmpty(model)?board:model)+" (chỉ đọc)"));
    Console.WriteLine("BEGIN");
    Console.WriteLine("SYS\t"+vendor+"\t"+model+"\t"+board+"\t"+ecFw+"\t"+Clean(prof)+"\t"+mode);
    if(hasWmi){
     int cpuT=hw.Where(x=>x.HardwareType==HardwareType.Cpu).Select(Temp).DefaultIfEmpty(0).Max();
     if(wmiManual>0&&timer.ElapsedMilliseconds>=6000)SetWmi(0);
     int curVal=wmiManual;
     Console.WriteLine("FAN\t/wmi/"+wmiKind+"\t"+board+" (WMI)\tChế độ quạt "+wmiKind.ToUpperInvariant()+"\t"+cpuT+"\t"+curVal+"\t"+wmiManual);
    }
    if(ec!=null){
     if(ec.Floor>0&&timer.ElapsedMilliseconds>6000)ec.Restore();
     try{
      int t=ec.Read(0x68),d=ec.Read(0x71);
      if(t<=0||t>110||d>150)throw new Exception("EC sensor");
      bool boost=ec.Floor==100&&ec.BoostActive();
      int rpm=ec.Tach();
      if(rpm>0)Console.WriteLine("TACH\t"+rpm);
      if(ec.Floor==100&&!boost)throw new Exception("Cooler Boost đã tắt ngoài ứng dụng");
      string boardTag=boost?"Cooler Boost • EC xác nhận đang bật":(board+"  /  "+ecFw);
      if(ec.DualFan){
       int gt=ec.Read(0x80),gd=ec.Read(0x89),grpm=ec.TachGpu();
       if(grpm>0)Console.WriteLine("TACH_GPU\t"+grpm);
       if(gt<=0||gt>115)gt=t;
       Console.WriteLine("FAN\t/ec/cpu\t"+boardTag+"\tQuạt CPU (EC)\t"+t+"\t"+d+"\t"+ec.CpuFloor);
       Console.WriteLine("FAN\t/ec/gpu\t"+boardTag+"\tQuạt GPU (EC)\t"+gt+"\t"+(gd<=150?gd:0)+"\t"+ec.GpuFloor);
      }else{
       Console.WriteLine("FAN\t/ec/fan\t"+boardTag+"\tQuạt chung CPU + GPU\t"+t+"\t"+d+"\t"+ec.Floor);
      }
     }catch(Exception e){try{ec.Restore();}catch{}Console.WriteLine("ERR "+e.Message);}
    }
    EmitSensors();
    foreach(var h in hw){
     var t=h.HardwareType.ToString();
     if(t=="Cpu"||t.StartsWith("Gpu")||t=="Motherboard"||t=="SuperIO")Console.WriteLine("HW\t"+Clean(h.Name)+"\t"+Temp(h)+"\t"+t);
     foreach(var s in h.Sensors.Where(x=>x.SensorType==SensorType.Fan&&x.Value.HasValue))Console.WriteLine("RPM\t"+Clean(s.Name)+"\t"+(int)s.Value.Value);
    }
    foreach(var s in sensors)Console.WriteLine("FAN\t"+s.Identifier+"\t"+Clean(s.Hardware.Name)+"\t"+Clean(s.Name)+"\t"+Temp(s)+"\t"+(int)(s.Value??-1)+"\t"+(manual.ContainsKey(s)?manual[s]:0));
    Console.WriteLine("END");
    if(args.Length>0||quit)break;Thread.Sleep(850);
   }while(!quit);
  }catch(Exception e){Console.Error.WriteLine(e);Console.WriteLine("ERR "+e.Message);}
  finally{try{if(ec!=null){ec.Restore();ec.Dispose();}}finally{if(!string.IsNullOrEmpty(wmiKind)&&wmiManual>0)SetWmi(0);foreach(var s in manual.Keys.ToArray())Reset(s);pc.Close();if(session!=null)session.Dispose();}}
 }
 static int Temp(ISensor s){return Temp(s.Hardware);}
}
