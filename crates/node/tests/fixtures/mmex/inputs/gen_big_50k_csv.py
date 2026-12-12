import sys, datetime
# Deterministic synthetic data (our own data, not MMEX code). 50 000 rows.
payees = ["Potraviny Lidl","Potraviny Tesco","Cerpacia stanica","Lekaren","Prenajimatel","Zamestnavatel","Elektraren","Plynaren","Internet SK","Mobil operator","Restauracia","Kino","Kniznica","Obchod s oblecenim","Nabytok","Autoservis","Parkovisko","Lekar","Skola","Darceky"]
cats = {"Potraviny Lidl":"Food:Groceries","Potraviny Tesco":"Food:Groceries","Cerpacia stanica":"Automobile:Gas","Lekaren":"Healthcare:Prescriptions","Prenajimatel":"Bills:Rent","Zamestnavatel":"Income:Salary","Elektraren":"Bills:Electricity","Plynaren":"Bills:Gas","Internet SK":"Bills:Internet","Mobil operator":"Bills:Telephone","Restauracia":"Food:Dining out","Kino":"Leisure:Movies","Kniznica":"Education:Books","Obchod s oblecenim":"Homeneeds:Clothing","Nabytok":"Homeneeds:Furnishing","Autoservis":"Automobile:Maintenance","Parkovisko":"Automobile:Parking","Lekar":"Healthcare:Physician","Skola":"Education:Tuition","Darceky":"Gifts"}
state = 216
def rnd():
    global state
    state = (state * 6364136223846793005 + 1442695040888963407) % (1 << 64)
    return state >> 33
start = datetime.date(2020,1,1)
days = (datetime.date(2024,12,31) - start).days + 1
out = sys.stdout
out.write("Date,Payee,Category,Amount,Notes\n")
rows = []
for i in range(50000):
    d = start + datetime.timedelta(days=(i * days) // 50000)
    p = payees[rnd() % len(payees)]
    if p == "Zamestnavatel":
        cents = 150000 + rnd() % 100000
    else:
        cents = -(100 + rnd() % 20000)
    amt = ("-" if cents < 0 else "") + "%d.%02d" % (abs(cents)//100, abs(cents)%100)
    out.write("%s,%s,%s,%s,big50k #%d\n" % (d.isoformat(), p, cats[p], amt, i+1))
