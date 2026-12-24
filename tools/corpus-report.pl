use strict;
use warnings;
use JSON::PP;
chdir shift or die;
sub readfile {
    open my $fh, '<', $_[0] or return '';
    local $/;
    return <$fh> // '';
}
sub clean {
    my $v = shift;
    $v =~ s/[\r\n\t]+/ /g;
    $v =~ s/^[=+@-]/'$&/;
    return $v;
}
open my $summary, '>', 'modules.tsv' or die;
open my $calls, '>', 'calls.jsonl' or die;
print $summary "file\tstatus\thandlers\tcalls\tresponses\tempty\terrors\tlive_required\tdetail\n";
my (%total,%outcomes,%handlers_total);
my $n = 0;
for my $path (split /\n/, readfile('list')) {
    my $i = ++$n;
    $path =~ s{^.*/modules/}{};
    my ($status,$detail) = ('pending','');
    my ($count,$ok,$empty,$errors,$live) = (0,0,0,0,0);
    my %handlers;
    for my $line (split /\n/, readfile("$i/calls.jsonl")) {
        my $row = decode_json($line);
        $row->{file} = $path;
        if ($row->{status} =~ /error/ && $row->{detail} =~ /requires live mode/i) {
            $row->{status} = 'live_required';
        }
        print $calls encode_json($row),"\n";
        my $s = $row->{status};
        $outcomes{$s}++;
        $count++;
        $handlers{$row->{handler}}{$s}++;
        if ($s eq 'live_required') { $live++ }
        elsif ($s =~ /error/) {
            $errors++;
            $detail ||= JSON::PP->new->utf8->encode($row->{detail});
        } elsif ($s eq 'empty') { $empty++ }
        else { $ok++ }
    }
    if (-f "$i/convert" || -f "$i/compile") {
        $status = -f "$i/convert" ? 'convert' : 'compile';
        $detail = readfile("$i/$status");
    } elsif (-f "$i/failed") {
        $status = readfile("$i/failed") == 124 ? 'timeout' : $count ? 'interrupted' : 'install_or_start';
        $detail = readfile("$i/install.err");
    } elsif (-f "$i/done") {
        $status = !$count ? 'no_handlers' : $errors ? ($ok ? 'mixed' : 'errors') : $live ? ($ok ? 'partial_live' : 'live_required') : !$ok ? 'silent' : $empty ? 'some_silent' : 'responses';
    }
    $total{$status}++;
    for my $h (values %handlers) {
        $handlers_total{($h->{error} || $h->{callback_error}) ? 'errors' : $h->{live_required} ? 'live_required' : $h->{empty} ? 'silent_input' : 'responses'}++;
    }
    print $summary join("\t",clean($path),$status,scalar(keys %handlers),$count,$ok,$empty,$errors,$live,clean($detail)),"\n";
}
print encode_json({files=>$n,modules=>\%total,handlers=>\%handlers_total,calls=>\%outcomes}),"\n";
