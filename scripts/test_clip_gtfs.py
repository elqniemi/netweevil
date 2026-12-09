import csv
import io
import tempfile
import unittest
import zipfile
from pathlib import Path

import clip_gtfs


FEED = {
    "agency.txt": "agency_id,agency_name\nA,Inside\nB,Outside\n",
    "stops.txt": (
        "stop_id,stop_name,stop_lat,stop_lon,parent_station\n"
        "in1,In 1,53.2,6.5,station\n"
        "in2,In 2,53.3,6.6,\n"
        "far,Far,52.0,5.0,\n"
        "other1,Other 1,51.0,4.0,\n"
        "other2,Other 2,51.1,4.1,\n"
        "station,Station,53.2,6.5,\n"
    ),
    "routes.txt": "route_id,agency_id,route_type\nr1,A,3\nr2,B,3\n",
    "trips.txt": (
        "route_id,service_id,trip_id,shape_id\n"
        "r1,wk,t1,s1\n"
        "r1,wk,t2,\n"
        "r2,we,t3,s3\n"
    ),
    "stop_times.txt": (
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n"
        "t1,08:00:00,08:00:00,in1,1\n"
        "t1,08:10:00,08:10:00,in2,2\n"
        "t2,09:00:00,09:00:00,in2,1\n"
        "t2,10:00:00,10:00:00,far,2\n"
        "t3,09:00:00,09:00:00,other1,1\n"
        "t3,09:30:00,09:30:00,other2,2\n"
    ),
    "calendar.txt": (
        "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n"
        "wk,1,1,1,1,1,0,0,20260101,20261231\n"
        "we,0,0,0,0,0,1,1,20260101,20261231\n"
    ),
    "shapes.txt": (
        "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence\n"
        "s1,53.2,6.5,1\ns1,53.3,6.6,2\ns3,51.0,4.0,1\n"
    ),
    "transfers.txt": (
        "from_stop_id,to_stop_id,transfer_type\nin1,in2,0\nin1,other1,0\n"
    ),
    "feed_info.txt": "feed_publisher_name,feed_lang\nTest,nl\n",
}


def column(archive: zipfile.ZipFile, name: str, field: str) -> list[str]:
    with archive.open(name) as raw:
        return [row[field] for row in csv.DictReader(io.TextIOWrapper(raw, encoding="utf-8"))]


class ClipGtfsTest(unittest.TestCase):
    def test_keeps_trips_that_call_in_the_box(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "feed.zip"
            target = Path(folder) / "clipped.zip"
            with zipfile.ZipFile(source, "w") as archive:
                for name, text in FEED.items():
                    archive.writestr(name, text)
            counts = clip_gtfs.clip(str(source), str(target), (6.0, 53.0, 7.0, 54.0))
            with zipfile.ZipFile(target) as archive:
                self.assertEqual(column(archive, "trips.txt", "trip_id"), ["t1", "t2"])
                # A kept trip keeps its stops outside the box.
                self.assertEqual(
                    sorted(column(archive, "stops.txt", "stop_id")),
                    ["far", "in1", "in2", "station"],
                )
                self.assertEqual(counts["stop_times.txt"], 4)
                self.assertEqual(column(archive, "routes.txt", "route_id"), ["r1"])
                self.assertEqual(column(archive, "agency.txt", "agency_id"), ["A"])
                self.assertEqual(column(archive, "calendar.txt", "service_id"), ["wk"])
                self.assertEqual(set(column(archive, "shapes.txt", "shape_id")), {"s1"})
                self.assertEqual(column(archive, "transfers.txt", "to_stop_id"), ["in2"])
                self.assertEqual(archive.read("feed_info.txt").decode(), FEED["feed_info.txt"])

    def test_rejects_a_bad_box(self) -> None:
        with self.assertRaises(Exception):
            clip_gtfs.parse_bbox("7,53,6,54")


if __name__ == "__main__":
    unittest.main()
