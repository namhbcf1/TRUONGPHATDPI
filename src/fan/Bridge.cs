using System;
using System.Linq;
using System.Collections.Generic;
using System.Collections.Concurrent;
using System.Threading;
using LibreHardwareMonitor.Hardware;
class Bridge {
 static Computer pc=new Computer{IsCpuEnabled=true,IsGpuEnabled=true,IsMotherboardEnabled=true};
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
 static void Main(string[] args){
 Ec ec=null;Mutex session=null;
 Console.OutputEncoding=new System.Text.UTF8Encoding(false);
 try{
 if(Ec.Board()){
 bool created;
 session=new Mutex(false,@"Global\FanDeck13Q1",out created);
 if(!created){Console.WriteLine("ERR FanDeck đang mở ở cửa sổ khác");return;}
 try{
 var device=new Ec();
 if(device.Check())ec=device;
 else{device.Dispose();Console.WriteLine("ERR Bảng quạt hoặc firmware không khớp. Không ghi EC.");}
 }catch(Exception e){Console.WriteLine("ERR EC: "+e.Message);}
 }
 pc.Open();foreach(var h in pc.Hardware)Add(h);
 var reader=new Thread(()=>{string l;while((l=Console.ReadLine())!=null)input.Enqueue(l);quit=true;});reader.IsBackground=true;
 if(args.Length==0)reader.Start();
 var timer=System.Diagnostics.Stopwatch.StartNew();
 do{
 foreach(var h in hw)h.Update();
 var sensors=hw.SelectMany(h=>h.Sensors).Where(s=>s.SensorType==SensorType.Control && s.Control!=null && (s.Hardware.HardwareType==HardwareType.SuperIO||s.Hardware.HardwareType.ToString().StartsWith("Gpu")) && s.Name.ToLowerInvariant().Contains("fan") && !s.Name.ToLowerInvariant().Contains("pump")).ToArray();
 string cmd;
 while(input.TryDequeue(out cmd)){
 if(cmd=="PING"){timer.Restart();continue;}
 if(cmd=="QUIT"){quit=true;break;}
 var p=cmd.Split(' ');int v;
 if(ec!=null&&p[0]=="/ec/fan"&&p.Length==2&&int.TryParse(p[1],out v)){
 try{
 if(v==0)ec.Restore();
 else if(timer.ElapsedMilliseconds<6000&&!quit)ec.Apply(v);
 }catch(Exception e){ec.Restore();Console.WriteLine("ERR "+e.Message);}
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
 Console.WriteLine("BEGIN");
 if(ec!=null){
 if(ec.Floor>0&&timer.ElapsedMilliseconds>6000)ec.Restore();
 try{
 int t=ec.Read(0x68),d=ec.Read(0x71);
 if(t<=0||t>110||d>150)throw new Exception("EC sensor");
 bool boost=ec.Floor==100&&ec.BoostActive();
 int rpm=ec.Tach();
 if(rpm>0)Console.WriteLine("TACH\t"+rpm);
 if(ec.Floor==100&&!boost)throw new Exception("Cooler Boost đã tắt ngoài ứng dụng");
 Console.WriteLine("FAN\t/ec/fan\t"+(boost?"Cooler Boost • EC xác nhận đang bật":"MS-13Q1  /  13Q1EMS1.301")+"\tQuạt chung CPU + GPU\t"+t+"\t"+d+"\t"+ec.Floor);
 }catch(Exception e){ec.Restore();Console.WriteLine("ERR "+e.Message);}
 }
 foreach(var h in hw){
 var t=h.HardwareType.ToString();
 if(t=="Cpu"||t.StartsWith("Gpu")||t=="Motherboard"||t=="SuperIO")Console.WriteLine("HW\t"+h.Name+"\t"+Temp(h)+"\t"+t);
 foreach(var s in h.Sensors.Where(x=>x.SensorType==SensorType.Fan&&x.Value.HasValue))Console.WriteLine("RPM\t"+s.Name+"\t"+(int)s.Value.Value);
 }
 foreach(var s in sensors)Console.WriteLine("FAN\t"+s.Identifier+"\t"+s.Hardware.Name+"\t"+s.Name+"\t"+Temp(s)+"\t"+(int)(s.Value??-1)+"\t"+(manual.ContainsKey(s)?manual[s]:0));
 Console.WriteLine("END");
 if(args.Length>0||quit)break;Thread.Sleep(850);
 }while(!quit);
 }catch(Exception e){Console.Error.WriteLine(e);Console.WriteLine("ERR "+e.Message);}
 finally{try{if(ec!=null){ec.Restore();ec.Dispose();}}finally{foreach(var s in manual.Keys.ToArray())Reset(s);pc.Close();if(session!=null)session.Dispose();}}
 }
 static int Temp(ISensor s){return Temp(s.Hardware);}
}
